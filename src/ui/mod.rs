//! fan-tune GUI — the single owner of the fan hardware while it runs: it stops
//! the background daemon at startup and hands control back (daemon via the
//! scheduled task) when it exits. One writer at a time.
//!
//! Design language: **THERMAL CORE v2** — a single measurable, operable
//! heat/flow instrument driven by real hardware telemetry, with one pure-white
//! anchor, 4 surface levels, 1 px hairlines, zero radius and no shadows.
//! Tokens and hand-drawn primitives live in [`theme`]; the interactive core
//! and its WGSL/CPU shaders live in [`thermal_core`].

use eframe::egui;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::algo::SAFE_DUTY;
use crate::config::{eval_curve, AppConfig, DriverBackend, FanChannelConfig, FanMode, FanProfile, SourceCombine};
use crate::i18n;
use crate::control::{ControlPass, FULL_DUTY, PassInput, QUIET_DUTY};
use crate::gpu::{GpuSample, GpuSource, GpuVendor};
use crate::chip::Chip;
use crate::nct::{NctReading, FAN_COUNT};
use crate::power::{self, CpuPower, EstimateInputs, PlatformEstimate, PowerSource, RamGen};
use crate::smbios::{self, SystemFacts};
use crate::telemetry::{Telemetry, TelemetrySnapshot};
use fan_tune::rgb::{self, Diffusion, RgbEngine, RgbProfile, Shape, Strategy};
use std::sync::OnceLock;

// ---------- palette ----------
//
// Colours are CORE_DARK invariant tokens, read through these accessors rather
// than baked in as constants. See `theme` for the token values.
mod theme;
mod thermal_core;

#[inline]
/// Resolve the CPU temperature for display, alerts and history. On Nuvoton
/// boards the SuperIO exposes a PECI mirror (`PECI_0 (CPU)` in `temps`); on
/// the ITE family there is no PECI register at all and the real CPU temperature
/// comes from the MSRs (`Tctl` on AMD, `LPn` on Intel) in `core_temps`.
/// Without this fallback the panel showed "—" and "未检测到 PECI 温度源"
/// even while `doctor` read Tctl 69 °C, and the CPU-overheat banner never fired.
fn cpu_temperature(temps: &[(String, f32)], core_temps: &[(String, f32)]) -> Option<f32> {
    temps
        .iter()
        .find(|(n, _)| n.contains("PECI"))
        .or_else(|| core_temps.first())
        .map(|(_, t)| *t)
}

#[inline]
/// Over-temperature warnings for the banner. Extracted because the same two
/// thresholds also decide the light controller's `alert` input — two copies
/// would drift, and "the fans are blowing but the banner says nothing" is
/// exactly the kind of disagreement that costs an afternoon.
fn build_alerts(temps: &[(String, f32)], core_temps: &[(String, f32)], nvme: &[(usize, f32)]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = cpu_temperature(temps, core_temps) {
        if t >= ALERT_CPU_C {
            out.push(i18n::trf("CPU {}°C 过热", &[&format!("{t:.0}")]));
        }
    }
    for (i, t) in nvme {
        if *t >= ALERT_DISK_C {
            out.push(i18n::trf("硬盘 {} {}°C 偏高", &[&i, &format!("{t:.0}")]));
        }
    }
    out
}

/// True when any alert condition holds — the light controller reads the same
/// rule as the banner, by construction rather than by copy.
fn any_alert(temps: &[(String, f32)], core_temps: &[(String, f32)], nvme: &[(usize, f32)]) -> bool {
    !build_alerts(temps, core_temps, nvme).is_empty()
}

/// Banner lines for the control pass's per-channel health. Write failures come
/// first: a fan whose duty writes are rejected is not under control at all,
/// which outranks a dead source (whose safe duty is at least still being
/// written). Pure so the ordering and wording are testable.
fn channel_status_alerts(safe_channels: [bool; FAN_COUNT], write_failing: [bool; FAN_COUNT]) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..FAN_COUNT {
        if write_failing[i] {
            out.push(i18n::trf("通道 {} 写入失败：风扇未受控制", &[&i]));
        }
    }
    for i in 0..FAN_COUNT {
        if safe_channels[i] {
            out.push(i18n::trf(
                "通道 {} 温度源失效 — 安全占空 {}%",
                &[&i, &format!("{SAFE_DUTY:.0}")],
            ));
        }
    }
    out
}

/// Average duty across the channels that actually report one. Dividing by the
/// full array length (the old formula) silently shrank the figure whenever a
/// channel was `None` (not driven / no reading).
#[allow(dead_code)]
fn average_duty(pcts: &[Option<f32>]) -> Option<f32> {
    let (sum, n) = pcts
        .iter()
        .filter_map(|x| *x)
        .fold((0.0f32, 0usize), |(s, n), v| (s + v, n + 1));
    (n > 0).then_some(sum / n as f32)
}

/// Sum of the GPUs that actually report a whole-card power draw. `None` when
/// no card answered — the caller must not present "0 W" as a measurement.
fn gpu_power_total(gpus: &[GpuSample]) -> Option<f32> {
    let (sum, any) = gpus.iter().fold((0.0f32, false), |(s, any), g| match g.power_w {
        Some(w) if w.is_finite() && w >= 0.0 => (s + w, true),
        _ => (s, any),
    });
    any.then_some(sum)
}

/// Measured power roll-up for the POWER block and the header instrument.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PowerMeasured {
    cpu_w: Option<f32>,
    gpu_w: Option<f32>,
    total_w: Option<f32>,
}

/// CPU package + GPU cards, each added only when measured. The total is
/// `None` when neither side reported anything (so the UI shows "—", not 0 W).
fn measured_power(cpu: &CpuPower, gpus: &[GpuSample]) -> PowerMeasured {
    let cpu_w = cpu
        .package_w
        .filter(|w| w.is_finite() && *w >= 0.0);
    let gpu_w = gpu_power_total(gpus);
    let total_w = match (cpu_w, gpu_w) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    };
    PowerMeasured { cpu_w, gpu_w, total_w }
}

/// Read SMBIOS once per process: chassis/RAM facts never change while we run,
/// and the read allocates the firmware-table buffer.
fn system_facts() -> &'static SystemFacts {
    static FACTS: OnceLock<SystemFacts> = OnceLock::new();
    FACTS.get_or_init(smbios::read)
}

/// Rated max draw of an unrated drive, matching `power.rs`'s typical value.
/// `estimate_platform` treats 0 as a real 0 W rating, so an absent rating must
/// be filled here rather than skipped (which would also shift the list).
#[allow(dead_code)]
const UNRATED_DRIVE_W: f32 = 3.0;

/// Assemble the estimate inputs from live telemetry and SMBIOS facts. Pure:
/// every field is a function of its arguments, which is what makes the cache
/// key below comparable.
/// RAM capacity for the estimate: live total when the OS reports one,
/// otherwise the SMBIOS installed size.
#[allow(dead_code)]
fn estimate_ram_gb(facts: &SystemFacts, sys: &SysInfo) -> f32 {
    if sys.ram_total.is_finite() && sys.ram_total > 0.0 {
        sys.ram_total
    } else {
        facts.installed_ram_gb
    }
}

#[allow(dead_code)]
fn estimate_inputs(
    facts: &SystemFacts,
    sys: &SysInfo,
    snap: &TelemetrySnapshot,
    fan_count: usize,
) -> EstimateInputs {
    EstimateInputs {
        dimm_count: (facts.dimm_count > 0).then_some(facts.dimm_count),
        ram_gb: estimate_ram_gb(facts, sys),
        // The SMBIOS parser does not expose the memory type; Unknown is the
        // conservative midpoint coefficient rather than a guess.
        ram_gen: RamGen::Unknown,
        drive_count: snap.drive_infos.len() as u32,
        drive_rated_max_w: snap
            .drive_infos
            .iter()
            .map(|d| d.rated_max_power_w.unwrap_or(UNRATED_DRIVE_W))
            .collect(),
        fan_count: fan_count as u32,
        cpu_package_w: snap.cpu_power.package_w.unwrap_or(0.0),
        gpu_w: gpu_power_total(&snap.gpu_samples).unwrap_or(0.0),
        has_discrete_gpu: snap
            .gpu_samples
            .iter()
            .any(|g| g.vendor != GpuVendor::Unknown),
        is_laptop: facts.is_portable(),
    }
}

/// Everything that changes the estimate, folded into comparable numeric bits
/// plus the CPU power stamp. Built from the raw sources without allocating, so
/// a cache hit costs no `Vec` at all; only a miss calls `estimate_inputs` and
/// `estimate_platform`.
#[derive(Clone, Debug, PartialEq)]
struct PowerEstimateKey {
    cpu_power_at: Option<Instant>,
    cpu_w: u32,
    gpu_w: u32,
    dimm_count: u32,
    ram_gb: u32,
    ram_gen: u8,
    drive_count: u32,
    /// Sum + rotated XOR of every drive rating's bits: order-independent
    /// (estimate_platform only sums them) and catches additions/changes.
    drive_w_sum: u64,
    drive_w_xor: u64,
    fan_count: u32,
    has_discrete_gpu: bool,
    is_laptop: bool,
}

#[allow(dead_code)]
fn power_estimate_key(
    facts: &SystemFacts,
    sys: &SysInfo,
    snap: &TelemetrySnapshot,
    fan_count: usize,
    cpu_power_at: Option<Instant>,
) -> PowerEstimateKey {
    let mut drive_w_sum = 0u64;
    let mut drive_w_xor = 0u64;
    for d in &snap.drive_infos {
        let bits = d.rated_max_power_w.unwrap_or(UNRATED_DRIVE_W).to_bits() as u64;
        drive_w_sum = drive_w_sum.wrapping_add(bits);
        drive_w_xor ^= bits.rotate_left(17);
    }
    PowerEstimateKey {
        cpu_power_at,
        cpu_w: snap.cpu_power.package_w.unwrap_or(0.0).to_bits(),
        gpu_w: gpu_power_total(&snap.gpu_samples).unwrap_or(0.0).to_bits(),
        dimm_count: if facts.dimm_count > 0 { facts.dimm_count } else { 0 },
        ram_gb: estimate_ram_gb(facts, sys).to_bits(),
        // RamGen::Unknown — see estimate_inputs.
        ram_gen: 2,
        drive_count: snap.drive_infos.len() as u32,
        drive_w_sum,
        drive_w_xor,
        fan_count: fan_count as u32,
        has_discrete_gpu: snap
            .gpu_samples
            .iter()
            .any(|g| g.vendor != GpuVendor::Unknown),
        is_laptop: facts.is_portable(),
    }
}

#[derive(Clone)]
struct PowerEstimateCache {
    key: PowerEstimateKey,
    out: PlatformEstimate,
}

fn power_source_label(s: PowerSource) -> &'static str {
    match s {
        PowerSource::IntelRapl => "Intel RAPL",
        PowerSource::AmdRapl => "AMD RAPL",
        PowerSource::None => i18n::tr("不支持"),
    }
}

fn gpu_source_label(s: GpuSource) -> &'static str {
    match s {
        GpuSource::Nvml => "NVML",
        GpuSource::Adl => "ADL",
        GpuSource::Igcl => "IGCL",
        GpuSource::NvidiaSmi => "nvidia-smi",
        GpuSource::None => i18n::tr("未检测到"),
    }
}

fn backend_label(b: DriverBackend) -> &'static str {
    match b {
        DriverBackend::Auto => i18n::tr("自动（首个可用后端）"),
        DriverBackend::Winring0 => "WinRing0",
        DriverBackend::Pawnio => "PawnIO",
    }
}

/// One line of the first-run capability report.
#[derive(Clone, Debug, PartialEq)]
struct CapabilityRow {
    ok: bool,
    name: String,
    detail: String,
}

impl CapabilityRow {
    fn new(ok: bool, name: &str, detail: impl Into<String>) -> Self {
        CapabilityRow { ok, name: name.to_string(), detail: detail.into() }
    }
}

/// Build the first-run capability checklist. Pure: all hardware probes are
/// reduced to plain values by the caller, so the row text/order is testable.
#[allow(clippy::too_many_arguments)]
fn capability_rows(
    chip_name: &str,
    fans: usize,
    cpu_temp_ok: bool,
    cpu_name: &str,
    power: &CpuPower,
    gpu_source: GpuSource,
    gpu_name: Option<&str>,
    storage_summary: &str,
    rgb_found: bool,
    rgb_detail: &str,
    backend: DriverBackend,
    cjk_font: Option<&str>,
) -> Vec<CapabilityRow> {
    let mut rows = Vec::new();

    rows.push(CapabilityRow::new(
        !chip_name.is_empty(),
        i18n::tr("风扇芯片"),
        if chip_name.is_empty() {
            i18n::tr("未检测到").to_string()
        } else {
            i18n::trf("{} · {} 通道", &[&chip_name, &fans])
        },
    ));

    let cpu_detail = if cpu_temp_ok {
        if cpu_name.is_empty() {
            power_source_label(power.source).to_string()
        } else {
            cpu_name.to_string()
        }
    } else {
        i18n::tr("未检测到 PECI 温度源").to_string()
    };
    rows.push(CapabilityRow::new(cpu_temp_ok, i18n::tr("CPU 温度"), cpu_detail));

    let gpu_ok = gpu_source != GpuSource::None;
    let gpu_detail = match (gpu_ok, gpu_name) {
        (true, Some(name)) if !name.is_empty() => {
            format!("{} · {name}", gpu_source_label(gpu_source))
        }
        (true, _) => gpu_source_label(gpu_source).to_string(),
        (false, _) => gpu_source_label(gpu_source).to_string(),
    };
    rows.push(CapabilityRow::new(gpu_ok, i18n::tr("显卡"), gpu_detail));

    rows.push(CapabilityRow::new(
        !storage_summary.is_empty(),
        i18n::tr("硬盘"),
        if storage_summary.is_empty() {
            i18n::tr("未检测到").to_string()
        } else {
            storage_summary.to_string()
        },
    ));

    let power_ok = power.source != PowerSource::None;
    let power_detail = if power_ok {
        match power.package_w.filter(|w| w.is_finite()) {
            Some(w) => format!("{} · {w:.1} W", power_source_label(power.source)),
            None => power_source_label(power.source).to_string(),
        }
    } else {
        power_source_label(power.source).to_string()
    };
    rows.push(CapabilityRow::new(power_ok, i18n::tr("CPU 功耗"), power_detail));

    rows.push(CapabilityRow::new(rgb_found, i18n::tr("灯效"), rgb_detail.to_string()));
    rows.push(CapabilityRow::new(true, i18n::tr("驱动后端"), backend_label(backend)));

    let (font_ok, font_detail) = match cjk_font {
        Some(name) if !name.is_empty() => (true, name.to_string()),
        _ => (false, i18n::tr("未找到（可把字体放到 exe 旁 fonts/）").to_string()),
    };
    rows.push(CapabilityRow::new(font_ok, i18n::tr("中文字体"), font_detail));

    rows
}

#[inline]
fn text() -> egui::Color32 {
    theme::t().fg
}
#[inline]
fn text_dim() -> egui::Color32 {
    theme::t().muted
}
#[inline]
fn accent() -> egui::Color32 {
    theme::t().accent
}
#[inline]
fn silver() -> egui::Color32 {
    theme::t().silver
}
#[inline]
fn warn() -> egui::Color32 {
    theme::t().warn
}
#[inline]
fn hot() -> egui::Color32 {
    theme::t().hot
}

/// Reading colour for a temperature: quiet grey → soft grey → accent → red.
fn temp_color(t: f32) -> egui::Color32 {
    theme::t().temp_color(t)
}


/// How many 2-second samples the left-panel history keeps (300 * 2s = 10 min).
pub const HIST_CAP: usize = 300;

/// CPU (PECI) temperature at or above which the banner warns.
const ALERT_CPU_C: f32 = 85.0;
/// Drive temperature at or above which the banner warns.
const ALERT_DISK_C: f32 = 65.0;

/// One 2-second sample of the history chart.
#[derive(Clone, Copy, Default)]
pub struct HistPoint {
    pub cpu: Option<f32>,
    pub nvme: Option<f32>,
    pub duty: f32,
    /// CPU package power in W, when RAPL reported one on this tick.
    pub cpu_w: Option<f32>,
    /// Sum of GPU card power in W, when any card reported one.
    pub gpu_w: Option<f32>,
}

pub struct Shared {
    pub reading: NctReading,
    /// per-logical-processor temps (MSR 0x19C), refreshed on the 2s beat
    pub core_temps: Vec<(String, f32)>,
    pub sys: SysInfo,
    pub chip: String,
    /// how many fan channels the detected chip actually has
    pub fans: usize,
    /// when the chip reading was last published: the control loop derives the
    /// chip source's own age from this, and the header's link age from it
    pub last_update: Instant,
    /// false until the poller has produced its first reading: lets the control
    /// loop tell "still warming up" (nothing to judge) apart from "the reading
    /// went empty or stale" (a dead source, count it).
    pub has_reading: bool,
    /// duty the control loop computed this tick per channel (None = not driven)
    pub targets: [Option<f32>; 7],
    /// per channel: temperature source unusable and counting towards safe duty
    pub failing: [bool; 7],
    /// per channel: currently held at the safe fallback duty
    pub safe_channels: [bool; 7],
    /// per channel: the last duty write was rejected by the hardware
    pub write_failing: [bool; 7],
    /// ring buffer for the left-panel history chart
    pub hist: VecDeque<HistPoint>,
}

/// Channel name shown to the user: `label` when set, `name` otherwise.
fn channel_display_name(c: &FanChannelConfig) -> String {
    if c.label.is_empty() {
        c.name.clone()
    } else {
        c.label.clone()
    }
}


#[derive(Default, Clone, Copy)]
pub struct SysInfo {
    pub cpu_load: f32,  // %
    pub ram_load: f32,  // %
    pub ram_used: f32,  // GB
    pub ram_total: f32, // GB
}

fn cpu_usage() -> Option<f32> {
    #[repr(C)]
    struct FT { lo: u32, hi: u32 }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemTimes(idle: *mut FT, kernel: *mut FT, user: *mut FT) -> i32;
    }
    let to_u64 = |ft: &FT| ((ft.hi as u64) << 32) | ft.lo as u64;
    unsafe {
        let (mut i1, mut k1, mut u1) = (FT { lo: 0, hi: 0 }, FT { lo: 0, hi: 0 }, FT { lo: 0, hi: 0 });
        if GetSystemTimes(&mut i1, &mut k1, &mut u1) == 0 {
            return None;
        }
        std::thread::sleep(Duration::from_millis(400));
        let (mut i2, mut k2, mut u2) = (FT { lo: 0, hi: 0 }, FT { lo: 0, hi: 0 }, FT { lo: 0, hi: 0 });
        if GetSystemTimes(&mut i2, &mut k2, &mut u2) == 0 {
            return None;
        }
        let idle = to_u64(&i2) - to_u64(&i1);
        let total = (to_u64(&k2) - to_u64(&k1)) + (to_u64(&u2) - to_u64(&u1));
        if total == 0 {
            return None;
        }
        Some(((total - idle) as f32 / total as f32 * 100.0).clamp(0.0, 100.0))
    }
}

fn ram_info() -> Option<(f32, f32, f32)> {
    // MEMORYSTATUSEX — nine fields, 64 bytes. A short struct makes the API
    // reject the call (dwLength must equal sizeof(MEMORYSTATUSEX)), which is
    // why this used to silently report 0/0 GB.
    #[repr(C)]
    struct MSX { dw_length: u32, dw_memory_load: u32, total: u64, avail: u64, total_page: u64, avail_page: u64, total_virt: u64, avail_virt: u64, avail_ext: u64 }
    // The call is rejected unless dwLength == sizeof(MEMORYSTATUSEX) == 64,
    // and the failure mode is a silent 0/0 GB report rather than an error —
    // this already happened once. Pin the size so it cannot happen again.
    const _: () = assert!(std::mem::size_of::<MSX>() == 64);
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(p: *mut MSX) -> i32;
    }
    let mut m = MSX {
        dw_length: std::mem::size_of::<MSX>() as u32,
        dw_memory_load: 0, total: 0, avail: 0, total_page: 0, avail_page: 0, total_virt: 0, avail_virt: 0, avail_ext: 0,
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return None;
        }
    }
    let total = m.total as f32 / 1073741824.0;
    let used = (m.total - m.avail) as f32 / 1073741824.0;
    Some((m.dw_memory_load as f32, used, total))
}

/// System stats poller thread (CPU load + RAM + per-core temps), ~2s cadence.
/// Also the single producer of the history ring buffer. GPU/drive stats come
/// from the telemetry hub — this loop must not spawn any tool of its own.
/// Monotonic origin for the sensor poller's slow-refresh schedule. Wall-clock
/// time can step backwards (NTP, resume from suspend); this cannot.
static POLL_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Human-readable text for a caught panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

fn sys_poller(shared: Arc<Mutex<Shared>>, driver: crate::driver::Driver, tel: Telemetry) {
    let mut panic_streak = false;
    loop {
        // A panic here used to kill the only CPU/RAM/core-temp producer and
        // freeze the panel silently. Report it once per streak and keep going.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cpu = cpu_usage();
            let ram = ram_info();
            // MSR reads hop cores via affinity — do it outside the shared lock
            let cores = crate::cpu::read_core_temps(&driver);
            let snap = tel.snapshot();
            if let Ok(mut s) = shared.lock() {
                if let Some((load, used, total)) = ram {
                    s.sys.ram_load = load;
                    s.sys.ram_used = used;
                    s.sys.ram_total = total;
                }
                if let Some(cl) = cpu {
                    s.sys.cpu_load = cl;
                }
                s.core_temps = cores;
                // history: one point per 2s tick (CPU temp / hottest drive / max duty)
                let cpu_t = cpu_temperature(&s.reading.temps, &s.core_temps);
                let hot_nvme = snap
                    .drives
                    .iter()
                    .map(|(_, t, _)| *t)
                    .fold(None, |a: Option<f32>, b| Some(a.map_or(b, |x| x.max(b))));
                let max_duty = s
                    .reading
                    .controls_pct
                    .iter()
                    .filter_map(|x| *x)
                    .fold(0.0f32, f32::max);
                s.hist.push_back(HistPoint {
                    cpu: cpu_t,
                    nvme: hot_nvme,
                    duty: max_duty,
                    cpu_w: snap.cpu_power.package_w,
                    gpu_w: gpu_power_total(&snap.gpu_samples),
                });
                while s.hist.len() > HIST_CAP {
                    s.hist.pop_front();
                }
            }
        }));
        match outcome {
            Ok(()) => panic_streak = false,
            Err(payload) => {
                if !panic_streak {
                    panic_streak = true;
                    glog(&format!(
                        "sys_poller panicked (it keeps trying): {}",
                        panic_message(&*payload)
                    ));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2000));
    }
}

/// The glyph slot at the left of a sensor row. The colour is carried by the
/// variant so a row can go quiet (line_dim / mark) without the caller having to
/// reason about which icon function wants which colour argument.
#[allow(dead_code)]
enum RowIcon {
    None,
    Temp(egui::Color32),
    Drive(egui::Color32),
    Chip(egui::Color32),
    Fan { color: egui::Color32, spin: f32 },
}


/// Left-panel history: temperature band (80 px) + duty band (36 px) sharing
/// one X axis, plus an independent power sparkline (26 px). The 2 s sampling
/// cadence is labelled explicitly — these traces are never dressed up as
/// high-frequency telemetry.
fn draw_history(ui: &mut egui::Ui, hist: &VecDeque<HistPoint>) {
    let tk = theme::t();
    let sample_note = i18n::tr("2s 采样 · 近 10 分钟");
    ui.horizontal(|ui| {
        ui.label(theme::micro(i18n::tr("历史"), tk.muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(theme::micro(sample_note, tk.mark));
        });
    });
    let n = hist.len();
    if n < 2 {
        let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 142.0), egui::Sense::hover());
        ui.painter().rect_filled(r, egui::Rounding::ZERO, tk.well);
        theme::box_line(ui.painter(), r, tk.hair);
        ui.painter().text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            i18n::tr("采集中..."),
            theme::Weight::Regular.font(theme::size::LABEL),
            text_dim(),
        );
        return;
    }
    let w = ui.available_width();
    let temp_h = 80.0;
    let duty_h = 36.0;
    let power_h = 26.0;
    let gap = 4.0;
    let x_at = |k: usize| k as f32 / (n - 1) as f32;

    // shared frame for the two bands
    let (bands, _) = ui.allocate_exact_size(egui::vec2(w, temp_h + duty_h + gap), egui::Sense::hover());
    let p = ui.painter();
    let temp_rect = egui::Rect::from_min_size(bands.left_top(), egui::vec2(w, temp_h));
    let duty_rect = egui::Rect::from_min_size(
        egui::pos2(bands.left(), bands.top() + temp_h + gap),
        egui::vec2(w, duty_h),
    );
    p.rect_filled(bands, egui::Rounding::ZERO, tk.well);
    theme::box_line(p, bands, tk.hair);
    theme::hline(p, egui::Rangef::new(bands.left(), bands.right()),
                 temp_rect.bottom() + gap * 0.5, tk.hair);
    let it = temp_rect.shrink(4.0);
    let id = duty_rect.shrink(4.0);
    let y_temp = |t: f32| it.bottom() - ((t - 20.0) / 80.0).clamp(0.0, 1.0) * it.height();
    let y_duty = |d: f32| id.bottom() - (d / 100.0).clamp(0.0, 1.0) * id.height();

    // 60°C guide on the temperature band, 50% guide on the duty band (same X)
    theme::hline(p, egui::Rangef::new(it.left(), it.right()), y_temp(60.0), tk.line_faint);
    theme::hline(p, egui::Rangef::new(id.left(), id.right()), y_duty(50.0), tk.line_faint);
    let tick_font = theme::Weight::Regular.font(theme::size::MICRO);
    p.text(egui::pos2(it.left() + 3.0, y_temp(60.0) - 2.0),
           egui::Align2::LEFT_BOTTOM, "60°", tick_font.clone(), tk.mark);
    p.text(egui::pos2(id.left() + 3.0, y_duty(50.0) - 2.0),
           egui::Align2::LEFT_BOTTOM, "50%", tick_font.clone(), tk.mark);

    let series = |pick: &dyn Fn(&HistPoint) -> Option<f32>,
                  y: &dyn Fn(f32) -> f32,
                  color: egui::Color32,
                  inner: egui::Rect,
                  width: f32| {
        let mut seg: Vec<egui::Pos2> = Vec::new();
        let flush = |seg: &mut Vec<egui::Pos2>| {
            if seg.len() >= 2 {
                p.add(egui::Shape::line(seg.clone(), egui::Stroke::new(width, color)));
            }
            seg.clear();
        };
        for (k, hp) in hist.iter().enumerate() {
            match pick(hp) {
                Some(v) => seg.push(egui::pos2(inner.left() + x_at(k) * inner.width(), y(v))),
                None => flush(&mut seg),
            }
        }
        flush(&mut seg);
        if let Some(hp) = hist.back() {
            if let Some(v) = pick(hp) {
                let c = egui::pos2(inner.left() + inner.width(), y(v));
                p.rect_filled(
                    egui::Rect::from_center_size(c, egui::Vec2::splat(4.0)),
                    egui::Rounding::ZERO,
                    color,
                );
            }
        }
    };

    // CPU temperature area gradient: trapezoid mesh, top alpha 32 → bottom 0.
    let mut cpu_pts: Vec<egui::Pos2> = Vec::new();
    for (k, hp) in hist.iter().enumerate() {
        if let Some(v) = hp.cpu {
            cpu_pts.push(egui::pos2(it.left() + x_at(k) * it.width(), y_temp(v)));
        }
    }
    if cpu_pts.len() >= 2 {
        let mut mesh = egui::Mesh::with_texture(egui::TextureId::default());
        let top = egui::Color32::from_rgba_unmultiplied(tk.accent.r(), tk.accent.g(), tk.accent.b(), 32);
        let bottom = egui::Color32::from_rgba_unmultiplied(tk.accent.r(), tk.accent.g(), tk.accent.b(), 0);
        for pair in cpu_pts.windows(2) {
            let a = mesh.vertices.len() as u32;
            mesh.colored_vertex(pair[0], top);
            mesh.colored_vertex(pair[1], top);
            mesh.colored_vertex(egui::pos2(pair[0].x, it.bottom()), bottom);
            mesh.colored_vertex(egui::pos2(pair[1].x, it.bottom()), bottom);
            mesh.add_triangle(a, a + 1, a + 2);
            mesh.add_triangle(a + 1, a + 3, a + 2);
        }
        p.add(egui::Shape::mesh(mesh));
    }

    series(&|hp| hp.nvme, &y_temp, tk.fg_soft, it, 1.0);
    series(&|hp| hp.cpu, &y_temp, tk.accent, it, 1.5);
    series(&|hp| Some(hp.duty), &y_duty, tk.silver.gamma_multiply(0.75), id, 1.2);

    // legend / live values inside each band
    p.text(egui::pos2(it.right() - 4.0, it.top() + 3.0),
           egui::Align2::RIGHT_TOP, i18n::tr("CPU / 硬盘"), tick_font.clone(), tk.muted);
    p.text(egui::pos2(id.right() - 4.0, id.top() + 2.0),
           egui::Align2::RIGHT_TOP, i18n::tr("占空"), tick_font.clone(), tk.muted);

    // independent power sparkline (26 px)
    let has_power = hist.iter().any(|hp| hp.cpu_w.is_some() || hp.gpu_w.is_some());
    if has_power {
        ui.add_space(theme::space::HALF);
        let (pr, _) = ui.allocate_exact_size(egui::vec2(w, power_h), egui::Sense::hover());
        let pp = ui.painter();
        pp.rect_filled(pr, egui::Rounding::ZERO, tk.well);
        theme::box_line(pp, pr, tk.hair);
        let ip = pr.shrink(3.0);
        let p_max = hist
            .iter()
            .flat_map(|hp| [hp.cpu_w, hp.gpu_w].into_iter().flatten())
            .fold(0.0f32, f32::max);
        let p_scale = ((p_max / 50.0).ceil() * 50.0).max(50.0);
        let cpu_w: Vec<f32> = hist.iter().map(|hp| hp.cpu_w.unwrap_or(0.0)).collect();
        let gpu_w: Vec<f32> = hist.iter().map(|hp| hp.gpu_w.unwrap_or(0.0)).collect();
        theme::spark(pp, ip, &gpu_w, 0.0, p_scale, tk.gpu_power_color());
        theme::spark(pp, ip, &cpu_w, 0.0, p_scale, tk.power_color());
        pp.text(egui::pos2(ip.right() - 2.0, ip.top()),
                egui::Align2::RIGHT_TOP, i18n::tr("功耗 W"), tick_font, tk.muted);
    }
}

// ---------- single writer: takeover / handover ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FanOverride {
    #[default]
    None,
    /// all channels 100%
    Full,
    /// all channels 40%
    Quiet,
}

/// Which override control a user click came from. Kept separate from
/// [`FanOverride`] so the toggle rule ("clicking the active one cancels it,
/// clicking the other switches") can be a pure, tested transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverrideChoice {
    Full,
    Quiet,
    Restore,
}

/// Next override state for a click, computed against the *shared* current
/// value under its lock. That removes the frame-local read-modify-write: a
/// tray menu action landing mid-frame can no longer be undone by a stale
/// frame-end write-back, and the user's click still wins over it deliberately.
fn override_after_click(cur: FanOverride, choice: OverrideChoice) -> FanOverride {
    match choice {
        OverrideChoice::Full => {
            if cur == FanOverride::Full {
                FanOverride::None
            } else {
                FanOverride::Full
            }
        }
        OverrideChoice::Quiet => {
            if cur == FanOverride::Quiet {
                FanOverride::None
            } else {
                FanOverride::Quiet
            }
        }
        OverrideChoice::Restore => FanOverride::None,
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

fn msg_box(text: &str, title: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, cap: *const u16, ty: u32) -> i32;
    }
    let t: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let c: Vec<u16> = title.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x40);
    }
}

/// Named-mutex single instance guard. Returns the mutex handle, which must be
/// kept alive for the process lifetime AND released (via [`release_singleton`])
/// right before handing over to a successor — otherwise the successor's own
/// guard refuses to start ("already running").
fn ensure_single_instance() -> Option<*mut core::ffi::c_void> {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(sa: *mut core::ffi::c_void, initial: i32, name: *const u16) -> *mut core::ffi::c_void;
        fn GetLastError() -> u32;
    }
    let name: Vec<u16> = "FanTuneGuiSingleton\0".encode_utf16().collect();
    let h = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    const ERROR_ALREADY_EXISTS: u32 = 183;
    if h.is_null() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        None
    } else {
        Some(h)
    }
}

/// Release the singleton mutex so a successor instance may start.
fn release_singleton(h: *mut core::ffi::c_void) {
    #[link(name = "kernel32")]
    extern "system" {
        fn CloseHandle(h: *mut core::ffi::c_void) -> i32;
    }
    unsafe {
        CloseHandle(h);
    }
}

/// Locate the GUI's top-level window without depending on its title: the title
/// changes with the active language, so a second launch under a different
/// language (or one made while the first instance was in Chinese) could not
/// find the running window. `pid != 0` restricts the search to that process's
/// top-level windows with a title and takes the first visible one (finding our
/// own window). `pid == 0` searches *every* process — that is the second-launch
/// path, where the already-running instance by definition lives in another
/// process and a current-pid filter could never see it — and matches on the
/// owner's executable image instead, also accepting a tray-hidden window (it
/// still carries its title) so the panel can be raised out of the tray.
fn find_gui_window(pid: u32) -> *mut core::ffi::c_void {
    type Hwnd = *mut core::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: extern "system" fn(Hwnd, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowThreadProcessId(h: Hwnd, pid: *mut u32) -> u32;
        fn GetClassNameW(h: Hwnd, buf: *mut u16, len: i32) -> i32;
        fn IsWindowVisible(h: Hwnd) -> i32;
        fn GetWindowRect(h: Hwnd, r: *mut Rect) -> i32;
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    /// The winit window class of the panel. Chosen over the window *title*
    /// because every title API (`GetWindowTextLengthW`, `GetWindowTextW`) is a
    /// `SendMessage` into the owning thread: on a tray-hidden panel that thread
    /// is parked in the event loop and never pumps, so those calls block
    /// forever — the tray click logged "showing panel" and then hung, which is
    /// exactly the "click does nothing" bug. `GetClassNameW` reads the class
    /// atom without sending a message, so it cannot block.
    const PANEL_CLASS: &str = "Window Class";
    /// Helper classes winit/wgpu/IME own. They are filtered by name rather
    /// than by "has a title", for the same no-message reason.
    const HELPER_CLASSES: [&str; 5] = [
        "wgpu Device Class",
        "ConsoleWindowClass",
        "MSCTFIME UI",
        "IME",
        "tooltips_class32",
    ];
    struct Finder {
        pid: u32,
        exe: String,
        found: Hwnd,
        best_score: i64,
    }
    extern "system" fn visit(h: Hwnd, lparam: isize) -> i32 {
        let f = unsafe { &mut *(lparam as *mut Finder) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if f.pid != 0 && pid != f.pid {
            return 1;
        }
        if f.pid == 0 && !owner_runs_same_exe(pid, &f.exe) {
            return 1;
        }
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, buf.as_mut_ptr(), buf.len() as i32) };
        let n = (n.max(0) as usize).min(buf.len());
        let class = String::from_utf16_lossy(&buf[..n]);
        if class == PANEL_CLASS {
            // the winit top-level window; rank by visibility then area in case
            // an old attempt's window is still alive
            let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            let area = if unsafe { GetWindowRect(h, &mut r) } != 0 {
                ((r.right - r.left).max(0) as i64) * ((r.bottom - r.top).max(0) as i64)
            } else {
                0
            };
            let visible = unsafe { IsWindowVisible(h) } != 0;
            let score = if visible { 1_000_000_000_000i64 } else { 0 } + area;
            if score > f.best_score {
                f.best_score = score;
                f.found = h;
            }
            return 1;
        }
        if HELPER_CLASSES.iter().any(|c| class.starts_with(c)) {
            return 1;
        }
        // Any other class: accept only when it is large and not a helper — a
        // future winit class rename must not strand the panel again.
        let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetWindowRect(h, &mut r) } == 0 {
            return 1;
        }
        let area = ((r.right - r.left).max(0) as i64) * ((r.bottom - r.top).max(0) as i64);
        if area < 200_000 {
            return 1;
        }
        let visible = unsafe { IsWindowVisible(h) } != 0;
        let score = if visible { 1_000_000_000_000i64 } else { 0 } + area;
        if score > f.best_score {
            f.best_score = score;
            f.found = h;
        }
        1
    }
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let mut f = Finder { pid, exe, found: std::ptr::null_mut(), best_score: -1 };
    unsafe { EnumWindows(visit, &mut f as *mut Finder as isize) };
    f.found
}

/// True when the process `pid` runs the same executable image as us, compared
/// by file name (case-insensitive — install dirs differ, the binary does not).
/// The cross-process counterpart of the pid filter: the second launch has no
/// windows of its own, so "which process" can only be answered by "which image".
fn owner_runs_same_exe(pid: u32, own: &str) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
        fn QueryFullProcessImageNameW(
            h: *mut core::ffi::c_void,
            flags: u32,
            buf: *mut u16,
            len: *mut u32,
        ) -> i32;
        fn CloseHandle(h: *mut core::ffi::c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    if own.is_empty() {
        return false;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            false
        } else {
            let ok = QueryFullProcessImageNameW(p, 0, buf.as_mut_ptr(), &mut len) != 0;
            CloseHandle(p);
            ok
        }
    };
    if !ok {
        return false;
    }
    let n = (len as usize).min(buf.len());
    let path = String::from_utf16_lossy(&buf[..n]);
    path.rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(own))
}

/// Show + focus a window handle through win32 directly.
fn show_and_focus(h: *mut core::ffi::c_void) {
    #[link(name = "user32")]
    extern "system" {
        fn SetWindowPos(
            h: *mut core::ffi::c_void,
            after: *mut core::ffi::c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn SetForegroundWindow(h: *mut core::ffi::c_void) -> i32;
    }
    // SetWindowPos with SWP_SHOWWINDOW instead of ShowWindow: ShowWindow
    // sends WM_SHOWWINDOW synchronously to the window's thread, and the tray
    // path runs on the watcher thread while the UI thread is parked in the
    // event loop — a synchronous cross-thread send there deadlocks (observed:
    // the watcher thread never returned from the tray click). SetWindowPos
    // only queues the show, so it returns immediately.
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const HWND_TOP: isize = 0;
    unsafe {
        // show first (unactivated, so no focus war with the tray), then raise
        SetWindowPos(
            h,
            HWND_TOP as *mut core::ffi::c_void,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        SetForegroundWindow(h);
    }
}

/// Bring the already-running instance's window to the front — called when a
/// second launch finds the singleton taken (double-clicking the exe while the
/// tray instance runs should open the panel, not dead-end on a message box).
fn focus_existing_window() -> bool {
    // pid 0 = any process: the running instance is not this process
    let h = find_gui_window(0);
    if h.is_null() {
        return false;
    }
    show_and_focus(h);
    true
}

/// Show + focus our own window through win32 directly.
///
/// While the window is hidden or minimized winit produces no redraw events,
/// so eframe runs no frames — and `ViewportCommand`s queued from another
/// thread (tray "显示面板", the maintenance watcher) would sit unapplied
/// forever. Those paths must wake the window with a real ShowWindow call;
/// being same-process, the call is also unaffected by UIPI (unlike anything
/// an external helper script could do from a lower integrity level).
fn wake_own_window() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsWindowVisible(h: *mut core::ffi::c_void) -> i32;
    }
    let h = find_gui_window(unsafe { GetCurrentProcessId() });
    if h.is_null() {
        glog("wake: no titled window of this process found");
        return;
    }
    let before = unsafe { IsWindowVisible(h) } != 0;
    show_and_focus(h);
    let after = unsafe { IsWindowVisible(h) } != 0;
    // the tray-click path is invisible from the outside (a hidden window gets
    // no frames and no logs of its own), so record what win32 actually did
    glog(&format!("wake: hwnd={h:p} visible {before} -> {after}"));
}

/// PowerShell regex equivalent of [`is_daemon_cmdline`], matched with
/// `-cmatch` (case-sensitive) so a path containing "daemon" never counts.
const DAEMON_CMDLINE_PATTERN: &str = r#"^\s*(?:"[^"]*"|\S+)\s+daemon(?:\s|$)"#;

/// True when the raw command line names `daemon` as its *first* argument.
///
/// Only the executable token is skipped: a binary installed under a folder
/// containing "daemon", or a `tray` instance (even with a path like
/// `C:\daemon\fan-tune.exe`), must never be mistaken for the daemon. The old
/// substring match with a case-insensitive PowerShell `-match` did both — and
/// a GUI that thought it was the daemon killed itself.
fn is_daemon_cmdline(cmdline: &str) -> bool {
    let s = cmdline.trim_start();
    let rest = if let Some(after) = s.strip_prefix('"') {
        match after.find('"') {
            Some(close) => &after[close + 1..],
            None => return false,
        }
    } else {
        match s.find(char::is_whitespace) {
            Some(i) => &s[i..],
            None => return false,
        }
    };
    // The argument must be separated from the executable by whitespace
    // (`"exe"daemon` is not a daemon launch).
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return false;
    }
    let rest = rest.trim_start();
    match rest.strip_prefix("daemon") {
        Some(after) => after.is_empty() || after.chars().next().is_some_and(char::is_whitespace),
        None => false,
    }
}

/// True if a `fan-tune.exe daemon` process is currently running. PowerShell
/// only hands back the raw command lines; the decision is made by the
/// unit-tested [`is_daemon_cmdline`] rule, the same one the graceful wait and
/// force-kill scripts express as a `-cmatch` regex.
fn daemon_alive() -> bool {
    use std::os::windows::process::CommandExt;
    let script = "Get-CimInstance Win32_Process -Filter \"Name='fan-tune.exe'\" | \
                  ForEach-Object { $_.CommandLine }";
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .any(is_daemon_cmdline),
        Err(_) => false,
    }
}

/// Block until no daemon process remains — polls inside a single PowerShell
/// instance (one spawn, not one per tick). true = daemon is gone.
fn wait_daemon_exit(timeout_ms: u64) -> bool {
    use std::os::windows::process::CommandExt;
    let script = format!(
        "$d=(Get-Date).AddMilliseconds({timeout_ms}); \
         while((Get-Date) -lt $d) {{ \
           $n=(Get-CimInstance Win32_Process -Filter \"Name='fan-tune.exe'\" | \
           Where-Object {{ $_.CommandLine -cmatch '{DAEMON_CMDLINE_PATTERN}' }} | \
           Measure-Object).Count; \
           if($n -eq 0) {{ exit 0 }}; Start-Sleep -Milliseconds 400 }}; exit 1"
    );
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(o) => o.status.success(),
        Err(_) => !daemon_alive(),
    }
}

/// Last resort: force-kill a daemon that would not stop gracefully. Never
/// targets `$PID` (ourselves), and matches only the `daemon` argument.
fn force_kill_daemon() -> bool {
    use std::os::windows::process::CommandExt;
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"Name='fan-tune.exe'\" | \
         Where-Object {{ ($_.CommandLine -cmatch '{DAEMON_CMDLINE_PATTERN}') -and ($_.ProcessId -ne $PID) }} | \
         ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force }}"
    );
    for _ in 0..3 {
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        if wait_daemon_exit(5000) {
            return true;
        }
    }
    false
}

/// GUI takes ownership of the fan hardware. Preferred path: ask the daemon to
/// exit via the sentinel file (clean handle teardown — keeps the driver
/// healthy). Only if that times out do we force-kill (which can wedge the
/// kernel driver until reboot). Never uses `schtasks /End` — the GUI itself
/// may BE the task instance (tray autostart), and /End would kill us.
///
/// Must run *before* the driver is opened: the daemon only sees the sentinel
/// and releases its device handle while it still owns the hardware lock. If
/// the GUI grabbed the lock first, the daemon would never stop and the GUI
/// would spin on bring-up retries until it gave up.
fn take_over_from_daemon(graceful_ms: u64) {
    if !daemon_alive() {
        return;
    }
    // 1) graceful: sentinel → daemon exits its loop and closes handles
    let sentinel = crate::driver::stop_sentinel_path();
    let _ = std::fs::write(&sentinel, "stop");
    let graceful = wait_daemon_exit(graceful_ms);
    let _ = std::fs::remove_file(&sentinel);
    if graceful {
        glog("daemon exited gracefully");
        return;
    }
    // 2) last resort: force kill
    glog("graceful stop timed out, forcing");
    if !force_kill_daemon() {
        glog("warning: daemon still alive after force attempts");
    }
}

/// A stop sentinel only asks *this* run to exit when it was written after the
/// process started (plus the filesystem timestamp tolerance). A leftover file
/// from a previous maintenance session otherwise makes a double-click appear
/// to do nothing — the old code silently exited on any pre-existing file.
const STOP_SENTINEL_SLACK: Duration = Duration::from_secs(2);

/// Examine the stop sentinel once: consume it, log why, and report whether it
/// is a fresh request for this run. Keeping the stale-file check in one place
/// lets both the round loop and the sleep-time watcher share the same rule.
fn check_bringup_stop(path: &std::path::Path, process_start: std::time::SystemTime) -> bool {
    if !path.exists() {
        return false;
    }
    let fresh = stop_sentinel_is_fresh(path, process_start);
    let _ = std::fs::remove_file(path);
    if !fresh {
        glog("ignoring stale stop sentinel left by a previous run");
    }
    fresh
}

fn stop_sentinel_is_fresh(
    path: &std::path::Path,
    process_start: std::time::SystemTime,
) -> bool {
    if !path.exists() {
        return false;
    }
    let cutoff = process_start + STOP_SENTINEL_SLACK;
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(mtime) => mtime > cutoff,
        Err(_) => false,
    }
}

/// Hand control to a successor on exit: a direct detached spawn, not the
/// scheduled task — the task refuses to start a second instance while ours
/// still runs (IgnoreNew), and the successor must open the driver device
/// BEFORE we release it, or the kernel driver unloads and hangs for minutes.
/// The task takes over again at the next logon. `mode` is "tray" for a normal
/// exit (GUI round-trip) or "daemon" when the GUI backend cannot start (e.g.
/// OpenGL 2.0+ unavailable on the display adapter): a headless successor
/// keeps the fans under control instead of respawning a GUI that would die
/// the same way in a loop. Returns whether a successor was launched; the
/// caller then waits briefly for the handle overlap. `env` is handed to the
/// successor — the panic-retry marker in `main` rides on it.
pub(crate) fn start_successor(mode: &str, env: &[(&str, &str)]) -> bool {
    use std::os::windows::process::CommandExt;
    if let Ok(exe) = std::env::current_exe() {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg(mode).creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
        for (k, v) in env {
            cmd.env(k, v);
        }
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        match cmd.spawn() {
            Ok(_) => return true,
            Err(e) => glog(&format!("successor spawn failed: {e}")),
        }
    }
    // last resort: the task scheduler (works once we have actually exited)
    for _ in 0..4 {
        if let Ok(o) = std::process::Command::new("schtasks")
            .args(["/Run", "/TN", "FanTune"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if o.status.success() {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(600));
    }
    false
}

// ---------- in-GUI control loop (the daemon's logic, ported) ----------

/// Resolve a temperature-source key ("nct:NAME" / "nvme:IDX" / "gpu:0")
/// against the poller thread's cached readings and the telemetry hub's
/// snapshot. Used by the panels; the control loop resolves through
/// [`crate::control`] with its own freshness rules.
fn resolve_key(
    key: &str,
    temps: &[(String, f32)],
    snap: &TelemetrySnapshot,
) -> Option<f32> {
    if let Some(idx) = key.strip_prefix("gpu:") {
        let i: usize = idx.parse().ok()?;
        return snap.gpus.iter().find(|(n, _, _)| *n == i).map(|(_, t, _)| *t);
    }
    // Legacy keys predating the index suffix referred to the first GPU.
    if key == "gpu" {
        return snap.gpus.first().map(|(_, t, _)| *t);
    }
    if let Some(idx) = key.strip_prefix("nvme:") {
        let i: usize = idx.parse().ok()?;
        return snap.drives.iter().find(|(n, _, _)| *n == i).map(|(_, t, _)| *t);
    }
    if let Some(name) = key.strip_prefix("nct:") {
        return temps.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
    }
    None
}

/// Write every non-Auto channel according to the config right now — the
/// immediate write after an overlay clears. Profile effects (gaming offset,
/// server smoothing/guard) are engine-side and land on the next tick.
fn apply_all_channels(
    nct: &Chip,
    cfg: &AppConfig,
    temps: &[(String, f32)],
    snap: &TelemetrySnapshot,
) {
    for (i, c) in cfg.channels.iter().enumerate().take(nct.fan_count()) {
        if !c.managed() {
            continue; // enabled: false = leave it to the BIOS
        }
        match c.mode {
            FanMode::Manual => {
                let _ = nct.set_duty_pct(i, c.manual_duty.clamp(0.0, 100.0));
            }
            FanMode::Curve => {
                let keys: &[String] = if c.sources.is_empty() {
                    std::slice::from_ref(&c.source)
                } else {
                    &c.sources
                };
                let vals: Vec<f32> = keys
                    .iter()
                    .filter_map(|k| resolve_key(k, temps, snap))
                    .collect();
                if vals.is_empty() {
                    continue; // same as the engine: nothing to follow yet
                }
                let t = match c.combine {
                    SourceCombine::Max => vals.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                    SourceCombine::Avg => vals.iter().sum::<f32>() / vals.len() as f32,
                };
                let _ = nct.set_duty_pct(i, eval_curve(&c.points, t));
            }
            // Budget channels are driven by the control loop's engine (it owns
            // the loop's persistent state); a one-shot write here has no
            // previous duty to nudge from — leave them to the loop.
            FanMode::Budget => {}
            FanMode::Auto => {}
        }
    }
}

/// Immediate hardware effect of a one-click override transition. The control
/// loop also sees the new state on its next tick, but the user expects the
/// click to do something now — and cancelling must hand Auto channels back to
/// the BIOS before re-applying the curves.
fn apply_override_effect(
    nct: &Chip,
    cfg: &AppConfig,
    temps: &[(String, f32)],
    snap: &TelemetrySnapshot,
    old: FanOverride,
    new: FanOverride,
) {
    if old == new {
        return;
    }
    match new {
        FanOverride::Full | FanOverride::Quiet => {
            let duty = if matches!(new, FanOverride::Full) {
                FULL_DUTY
            } else {
                QUIET_DUTY
            };
            for (i, c) in cfg.channels.iter().enumerate().take(nct.fan_count()) {
                if !c.managed() || c.protected {
                    continue; // pump / enabled:false are not dragged along; a laptop-locked channel is unwriteable — same rule as the control loop
                }
                let _ = nct.set_duty_pct(i, duty);
            }
        }
        FanOverride::None => {
            for (i, c) in cfg.channels.iter().enumerate().take(nct.fan_count()) {
                if matches!(c.mode, FanMode::Auto) {
                    nct.restore_auto(i);
                }
            }
            apply_all_channels(nct, cfg, temps, snap);
        }
    }
}

/// Publish this pass's per-channel target duties for the UI (D1).
fn publish_targets(shared: &Arc<Mutex<Shared>>, targets: [Option<f32>; crate::nct::MAX_CONTROL_CHANNELS]) {
    if let Ok(mut s) = shared.lock() {
        s.targets = std::array::from_fn(|i| targets[i]);
    }
}

/// Publish the pass's per-channel health flags so the cards and the alert
/// banner can show failing sources, safe duty and rejected writes.
fn publish_pass_status(
    shared: &Arc<Mutex<Shared>>,
    failing: [bool; crate::nct::MAX_CONTROL_CHANNELS],
    safe_channels: [bool; crate::nct::MAX_CONTROL_CHANNELS],
    write_failing: [bool; crate::nct::MAX_CONTROL_CHANNELS],
) {
    if let Ok(mut s) = shared.lock() {
        s.failing = std::array::from_fn(|i| failing[i]);
        s.safe_channels = std::array::from_fn(|i| safe_channels[i]);
        s.write_failing = std::array::from_fn(|i| write_failing[i]);
    }
}

/// Everything the light strategies may read, in the same key space the fan
/// curves use (`nct:...`, `gpu:0`, `nvme:i`) so the panel can offer one list.
fn rgb_inputs(
    shared: &Arc<Mutex<Shared>>,
    cfg: &Arc<Mutex<AppConfig>>,
    ovr: &Arc<Mutex<FanOverride>>,
    tel: &Telemetry,
) -> rgb::Inputs {
    let mut inp = rgb::Inputs::default();
    let snap = tel.snapshot();
    if let Ok(s) = shared.lock() {
        inp.temps.extend(s.reading.temps.iter().cloned());
        for (i, t, _) in &snap.gpus {
            inp.temps.push((format!("gpu:{i}"), *t));
        }
        for (i, t, _) in &snap.drives {
            inp.temps.push((format!("nvme:{i}"), *t));
        }
        for (i, d) in s.reading.controls_pct.iter().enumerate().take(7) {
            inp.duty[i] = *d;
        }
        // the same rule as the banner, by construction: one definition, so
        // the lights cannot disagree with what the panel is telling you
        let drive_temps: Vec<(usize, f32)> =
            snap.drives.iter().map(|(i, t, _)| (*i, *t)).collect();
        inp.alert = any_alert(&s.reading.temps, &s.core_temps, &drive_temps);
    }
    if let Ok(c) = cfg.lock() {
        inp.profile = match c.profile {
            FanProfile::Standard => 0,
            FanProfile::Gaming => 1,
            FanProfile::Server => 2,
        };
    }
    if let Ok(o) = ovr.lock() {
        inp.quiet = matches!(*o, FanOverride::Quiet);
        inp.full = matches!(*o, FanOverride::Full);
    }
    inp
}

/// Strategy kinds the panel offers, in menu order (translated at read time).
fn strategy_kinds() -> [&'static str; 6] {
    [
        i18n::tr("关闭"),
        i18n::tr("固定色"),
        i18n::tr("温度色阶"),
        i18n::tr("温度水位"),
        i18n::tr("占空色"),
        i18n::tr("状态色"),
    ]
}

fn strategy_kind(s: &Strategy) -> usize {
    match s {
        Strategy::Off => 0,
        Strategy::Static { .. } => 1,
        Strategy::TempColor { .. } => 2,
        Strategy::TempLevel { .. } => 3,
        Strategy::DutyColor { .. } => 4,
        Strategy::Status { .. } => 5,
    }
}

fn strategy_kind_label(s: &Strategy) -> &'static str {
    strategy_kinds()[strategy_kind(s)]
}

/// Switch a segment to another strategy kind, carrying over the colours the
/// user already tuned where the kinds share them.
fn strategy_with_kind(prev: &Strategy, kind: usize, source: &str) -> Strategy {
    let (cold, warm) = match prev {
        Strategy::TempColor { cold, warm, .. } | Strategy::TempLevel { cold, warm, .. } => {
            (*cold, *warm)
        }
        Strategy::Static { color } => (*color, *color),
        _ => ([0, 0, 255], [255, 0, 0]),
    };
    match kind {
        1 => Strategy::Static { color: warm },
        2 => Strategy::TempColor {
            source: source.to_string(),
            cold,
            warm,
            t_cold: 30.0,
            t_warm: 75.0,
        },
        3 => Strategy::TempLevel {
            source: source.to_string(),
            cold,
            warm,
            t_min: 30.0,
            t_max: 75.0,
        },
        4 => Strategy::DutyColor { channel: 0, low: cold, high: warm },
        5 => Strategy::Status {
            standard: [0, 60, 130],
            gaming: [130, 70, 0],
            server: [0, 90, 90],
            quiet: [12, 12, 24],
            full: [255, 40, 0],
            alert: [255, 0, 0],
        },
        _ => Strategy::Off,
    }
}

/// Sensor picker for a light strategy: one list, the same keys the fan curves
/// offer (`nct:...`, `gpu:0`, `nvme:i`).
fn source_combo(ui: &mut egui::Ui, id: usize, source: &mut String, keys: &[String]) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(("rgbsrc", id))
        .selected_text(source.clone())
        .width(180.0)
        .show_ui(ui, |ui| {
            for k in keys {
                if ui.selectable_value(source, k.clone(), k).changed() {
                    changed = true;
                }
            }
        });
    changed
}

/// Save the config for a toast: the failure is appended to the message instead
/// of being dropped — the panel used to announce "配置已保存" even when the
/// write had failed.
fn save_toast(cfg: &AppConfig, msg: String) -> String {
    match cfg.save() {
        Ok(()) => msg,
        Err(e) => i18n::trf("{}（保存失败：{}）", &[&msg, &e]),
    }
}

/// The GUI owns the hardware, so this thread keeps curves enforced while the
/// window is hidden (tray) or the user is just watching. Same safety rules as
/// the old daemon: panic-isolated passes, safe duty on dead temp sources.
/// Curve channels are evaluated by the shared algorithm engine; inputs come
/// from the poller's cache, this thread only ever writes.
fn control_loop(
    nct: Arc<Chip>,
    shared: Arc<Mutex<Shared>>,
    cfg: Arc<Mutex<AppConfig>>,
    ovr: Arc<Mutex<FanOverride>>,
    pulse: Arc<Mutex<Option<(usize, Instant)>>>,
    tel: Telemetry,
) {
    let mut pass = ControlPass::new(FAN_COUNT);
    let glogf = |msg: &str| glog(msg);
    loop {
        let interval_ms = cfg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interval_ms
            .max(500);
        // one control pass; a panic here must not kill the only controller
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (temps, cpu_temps, has_data, chip_age_ms) = match shared.lock() {
                Ok(s) => (
                    s.reading.temps.clone(),
                    s.core_temps.clone(),
                    s.has_reading,
                    s.has_reading.then(|| s.last_update.elapsed().as_millis()),
                ),
                // poisoned lock: treat every source as dead, not as "fine"
                Err(_) => (vec![], vec![], true, None),
            };
            // Each producer carries its own age now: the chip snapshot's age
            // comes from the `Instant` above, the drives and GPUs come from the
            // telemetry hub with the stamp of their own last successful poll.
            let snap = tel.snapshot();
            // A poisoned lock is not "no configuration": the derived default
            // used to be an empty channel list, which silently stopped every
            // write from then on. Recover the data the poisoned guard holds.
            let cfg_snap = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let ov = *ovr.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();

            let out = pass.run(
                &nct,
                &cfg_snap,
                PassInput {
                    temps: &temps,
                    chip_age_ms,
                    cpu: &cpu_temps,
                    drives: &snap.drives,
                    gpus: &snap.gpus,
                    overlay: match ov {
                        FanOverride::Full => Some(100.0),
                        FanOverride::Quiet => Some(QUIET_DUTY),
                        FanOverride::None => None,
                    },
                    pulse: *pulse.lock().unwrap_or_else(|e| e.into_inner()),
                    has_data,
                },
                now,
                &glogf,
            );
            if out.pulse_expired && !out.pulse_handback_failed {
                *pulse.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            publish_targets(&shared, out.written);
            publish_pass_status(&shared, out.failing, out.safe_channels, out.write_failing);
        }));
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
}

/// Absolute log path next to the exe (the GUI has no console). Relative paths
/// depended on whatever working directory the scheduler or a shortcut gave us.
fn gui_log_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fan-tune-gui.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("fan-tune-gui.log"))
}

/// Append a milestone line to fan-tune-gui.log (the GUI has no console).
/// Identical consecutive lines within 5 s are dropped (an RGB write failure
/// used to append a line per tick and bury every other event); the file
/// rotates at 512 KB like main.rs's daemon log. `[gui] ` stays the prefix the
/// log-analysis scripts look for.
fn glog(msg: &str) {
    use std::io::Write;
    static LAST: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev, at)) = last.as_ref() {
            if prev == msg && at.elapsed() < Duration::from_secs(5) {
                return;
            }
        }
        *last = Some((msg.to_string(), Instant::now()));
    }
    let path = gui_log_path();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 512 * 1024 {
            let _ = std::fs::rename(&path, path.with_extension("log.old"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[gui] {msg}");
    }
}

/// Absolute path of the GUI maintenance-stop sentinel (next to the exe).
/// Writing this file makes the GUI exit through its normal path — a
/// force-kill can leave the kernel driver transiently unloadable for
/// minutes, so maintenance should always use the sentinel.
fn gui_stop_sentinel_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fan-tune-gui-stop.req")))
        .unwrap_or_else(|| std::path::PathBuf::from("fan-tune-gui-stop.req"))
}

/// "Show the panel" request, next to the exe. Written by a second launch
/// (`fan-tune.exe show`) and consumed by the running instance's watcher
/// thread; it is the only raise path that works from a lower integrity level,
/// because a second launch has no window of its own to show and SetForeground
/// Window from another process is blocked by UIPI once the panel is hidden.
fn gui_show_sentinel_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fan-tune-gui-show.req")))
        .unwrap_or_else(|| std::path::PathBuf::from("fan-tune-gui-show.req"))
}

/// The show sentinel, for the CLI (`fan-tune.exe show`). Same file the running
/// instance watches; a second launch that finds the singleton taken writes it
/// as well, so double-clicking the exe raises the tray panel even from a
/// non-elevated shell.
pub fn show_sentinel_path() -> std::path::PathBuf {
    gui_show_sentinel_path()
}

/// While this file exists the light controller is handed to whoever is
/// calibrating (`rgb-tool`), the same way the fan hardware is handed over for
/// maintenance: create it before poking the lights, delete it to take them back.
fn rgb_yield_sentinel_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fan-tune-rgb-yield.req")))
        .unwrap_or_else(|| std::path::PathBuf::from("fan-tune-rgb-yield.req"))
}

pub fn run(minimized: bool) -> Result<(), String> {
    // The poller's slow-refresh schedule is measured from here (see
    // `POLL_START`): a monotonic origin cannot be stepped backwards by NTP or
    // by a suspend/resume cycle.
    let _ = POLL_START.set(Instant::now());
    // Wall-clock instant this process started: a leftover stop sentinel is
    // recognised as stale by comparing its mtime against this (see A3).
    let process_start = std::time::SystemTime::now();
    let singleton = match ensure_single_instance() {
        Some(h) => h,
        None => {
            // second launch: ask the running instance to raise its panel. Two
            // paths, because either can fail alone: (a) the sentinel — the
            // running instance's watcher thread does the ShowWindow from
            // inside itself, which works across integrity levels; (b) the
            // direct SetForegroundWindow below, which works when this launch
            // is elevated like the running panel. (a) is written first: it is
            // the one that works from a normal shell.
            let _ = std::fs::write(gui_show_sentinel_path(), b"show\n");
            if !focus_existing_window() {
                msg_box(
                    i18n::tr("fan-tune 已在后台运行（正在启动中，稍后托盘图标会出现）。"),
                    i18n::tr("风扇调校"),
                );
            }
            return Err("another GUI instance is already running".into());
        }
    };

    // Config first: it decides which ring-0 backend to prefer (and a corrupt
    // file is worth telling the user about before we touch hardware). Peek the
    // language before the full load so the load warning is already emitted in
    // the configured language.
    i18n::set_language(i18n::lang_for_code(&crate::config::peek_language_code()));
    let (cfg_loaded, cfg_warn) = AppConfig::load();
    i18n::set_language(effective_lang(&cfg_loaded));
    if let Some(w) = &cfg_warn {
        // The curves cannot be re-derived, so the user has to know their file
        // was moved aside. Never a modal for an autostart (tray) instance: a
        // dialog nobody can see is how a process ends up stuck holding the
        // hardware lock.
        glog(&format!("config problem: {w}"));
        if !minimized {
            msg_box(w, i18n::tr("风扇调校 · 配置问题"));
        }
    }
    let backend_pref = cfg_loaded.backend;
    let renderer_pref = cfg_loaded.renderer.clone();
    // Give a running daemon twice its own control period (at least the old
    // 8 s) to notice the sentinel and close its device handle cleanly.
    let graceful_ms = 8000u64.max(cfg_loaded.interval_ms.saturating_mul(2));
    // CORE_DARK is a global invariant — no palette switching. The config's
    // legacy ui_theme field is ignored; cosmetics never block hardware bring-up.
    let cfg: Arc<Mutex<AppConfig>> = Arc::new(Mutex::new(cfg_loaded));
    let ovr: Arc<Mutex<FanOverride>> = Arc::new(Mutex::new(FanOverride::None));

    // Hand over BEFORE opening the driver. The daemon only processes the stop
    // sentinel and releases its own device handle while it still owns the
    // hardware lock; opening the driver first leaves the GUI spinning on
    // bring-up retries until it gives up (~8 minutes) because the lock never
    // comes free.
    take_over_from_daemon(graceful_ms);
    glog("pre-open takeover done");
    eprintln!("[takeover] GUI is now the single fan controller");

    // Driver bring-up with patience. Right after logon the SCM, vendor tools
    // and kernel-driver installs can be mid-churn for minutes (observed: a
    // driver-install storm at first logon racing our startup). Each round here
    // is a full ~30s install_and_open sweep; keep going for ~8 minutes
    // instead of failing the whole startup after 40 seconds. The warning box
    // is informational and runs on its own thread — it never blocks a retry.
    let driver = {
        let mut opened = None;
        let mut warned = false;
        let mut last_err = String::from("unknown");
        // Check the maintenance sentinel during the 30 s retry sleeps too:
        // previously it was only examined at the top of each round, so a
        // request written mid-sleep sat ignored for up to 30 s.
        let stop_req = gui_stop_sentinel_path();
        let stop_during_bringup = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let flag = stop_during_bringup.clone();
            let path = stop_req.clone();
            std::thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    if check_bringup_stop(&path, process_start) {
                        flag.store(true, Ordering::Relaxed);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(400));
                }
            });
        }
        for round in 1..=8 {
            // A stop request only counts when written after this run started;
            // anything older is a leftover from a previous maintenance session
            // and must not make a double-click silently exit.
            if check_bringup_stop(&stop_req, process_start)
                || stop_during_bringup.load(Ordering::Relaxed)
            {
                glog("stop request during bring-up — exiting for maintenance");
                stop_during_bringup.store(true, Ordering::Relaxed);
                release_singleton(singleton);
                return Ok(());
            }
            match crate::driver::Driver::install_and_open(backend_pref) {
                Ok(d) => {
                    if stop_during_bringup.load(Ordering::Relaxed) {
                        glog("stop request arrived during driver open — exiting for maintenance");
                        release_singleton(singleton);
                        return Ok(());
                    }
                    glog(&format!("driver open (round {round})"));
                    opened = Some(d);
                    break;
                }
                Err(e) => {
                    glog(&format!("driver open failed (round {round}): {e}"));
                    last_err = e;
                    // tray/autostart instances stay silent — a popup over a game
                    // or a fullscreen app is worse than a late tray icon; only
                    // an interactive launch (double-click) gets the notice
                    if round == 2 && !warned && !minimized {
                        warned = true;
                        let hint = crate::driver::environment_hint()
                            .map(|h| i18n::trf("\n\n还可能是因为：\n{}", &[&h]))
                            .unwrap_or_default();
                        let msg = i18n::trf(
                            "风扇驱动暂时打不开，已在后台自动重试（每 30 秒一次，最多约 8 分钟）。\n\n最后一次错误：{}\n\n界面会在驱动就绪后自动出现，无需等这个提示。\n如果一直失败：重启电脑即可恢复。{}",
                            &[&last_err, &hint],
                        );
                        std::thread::spawn(move || msg_box(&msg, i18n::tr("风扇调校 · 自动重试中")));
                    }
                    // Short slices so the sentinel is noticed promptly as well.
                    for _ in 0..60 {
                        if stop_during_bringup.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        }
        stop_during_bringup.store(true, Ordering::Relaxed);
        match opened {
            Some(d) => d,
            None => {
                // Giving up means nobody is controlling the fans: say so out
                // loud (the tray autostart instance has no other way to report
                // this, and it used to fail completely silently).
                let hint = crate::driver::environment_hint()
                    .map(|h| i18n::trf("\n\n可能的原因：\n{}", &[&h]))
                    .unwrap_or_default();
                let msg = i18n::trf(
                    "风扇驱动 8 轮重试都没能打开，程序退出。\n\n最后一次错误：{}{}\n\n风扇会停在最后一次设定（当前没有程序在控速）。重启电脑通常即可恢复。",
                    &[&last_err, &hint],
                );
                glog(&format!("giving up on driver: {last_err}"));
                if !minimized {
                    // An autostart (tray) instance must never block on a modal
                    // nobody can see: it would sit there holding the hardware
                    // lock forever (observed for real).
                    msg_box(&msg, i18n::tr("风扇调校 · 启动失败"));
                }
                release_singleton(singleton);
                return Err(format!("driver open failed after all retry rounds: {last_err}"));
            }
        }
    };
    // Fallback after the handle is ours: a daemon that re-appeared (or refused
    // to stop during the pre-open handover) must not share the board.
    if daemon_alive() {
        glog("daemon still alive after driver open — forcing");
        if !force_kill_daemon() {
            glog("warning: daemon still alive after force attempts");
        }
    }
    glog("driver open");

    let nct: Arc<Chip> = match Chip::detect(driver) {
        Ok(n) => Arc::new(n),
        Err(e) => {
            glog(&format!("chip detection failed: {e}"));
            if !minimized {
                msg_box(
                    &i18n::trf(
                        "驱动已就绪，但检测不到支持的 SuperIO 芯片（Nuvoton / ITE）。\n\n错误：{}",
                        &[&e],
                    ),
                    i18n::tr("风扇调校 · 硬件错误"),
                );
            }
            // Never leave the fans on the last duty with nobody controlling
            // them: hand the hardware to the headless daemon. Exit 0 when that
            // worked so the scheduled task does not loop the GUI back up.
            release_singleton(singleton);
            if start_successor("daemon", &[]) {
                glog("chip detection failed — headless daemon takes the fans");
                return Ok(());
            }
            return Err(e);
        }
    };
    glog("nct detected");

    // The producers that do not need the SuperIO chip (GPU, drives, CPU power)
    // run on their own threads inside the hub, each reading stamped with its
    // own take time. The sensor thread below stays chip-only so a slow
    // smartctl/nvidia-smi sweep can no longer delay the chip reading.
    let tel_log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|m: &str| glog(m));
    let tel = Telemetry::spawn(nct.driver(), true, tel_log);
    {
        // One diagnostic line once the pollers have settled: which GPU and
        // drive backends actually came up, plus the CPU model and package
        // power. One-shot (not per frame) so a missing sensor cannot spam.
        let tel = tel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            let snap = tel.snapshot();
            let power = match snap.cpu_power.package_w {
                Some(w) => format!("{w:.1} W"),
                None => "—".to_string(),
            };
            glog(&format!(
                "telemetry: gpu={:?} storage={} cpu={} package={} age={:?}",
                snap.gpu_source,
                snap.storage_summary,
                snap.cpu_name,
                power,
                snap.cpu_power_at.map(|t| t.elapsed().as_millis())
            ));
        });
    }

    let shared = Arc::new(Mutex::new(Shared {
        reading: NctReading::default(),
        core_temps: vec![],
        sys: SysInfo::default(),
        chip: i18n::trf(
            "{} · {} 通道 · 端口 0x{}",
            &[
                &nct.chip_name(),
                &nct.fan_count(),
                &format!("{:04X}", nct.base_port()),
            ],
        ),
        fans: nct.fan_count(),
        last_update: Instant::now(),
        has_reading: false,
        targets: [None; 7],
        failing: [false; 7],
        safe_channels: [false; 7],
        write_failing: [false; 7],
        hist: VecDeque::new(),
    }));
    // (App is built a few lines below; see its field initialisers)
    // Self-heal: every channel the config leaves on "Auto" must really be on the
    // BIOS. A previous process — or an overlay nobody cancelled — can have left
    // it latched in software mode at an arbitrary duty, and the persisted
    // originals file lets us hand it back even after a restart. On ITE the
    // sidecar holds every pending original, so start with those.
    {
        let cfg_now = cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut healed = nct.restore_pending();
        for (i, c) in cfg_now.channels.iter().enumerate().take(nct.fan_count()) {
            if matches!(c.mode, FanMode::Auto) && nct.restore_auto(i) {
                healed += 1;
            }
        }
        if healed > 0 {
            glog(&format!("handed {healed} Auto channel(s) back to the BIOS"));
        }
    }

    {
        let nct = nct.clone();
        let shared = shared.clone();
        std::thread::spawn(move || {
            // The voltage block is display-only and a third of the port
            // traffic, so it still refreshes on a slow 10 s slot measured from
            // a monotonic origin (NTP/suspend cannot step it backwards).
            let mut last_cycle = u32::MAX;
            loop {
                // A panic here used to kill the only temperature producer: the
                // control loop would then follow a frozen reading for ever (the
                // staleness check now catches it, but not dying is better).
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let cycle = (POLL_START.get_or_init(Instant::now).elapsed().as_secs() / 10) as u32;
                    let slow = cycle != last_cycle;
                    last_cycle = cycle;
                    let r = nct.read_all(slow);
                    if let Ok(mut s) = shared.lock() {
                        s.reading = r;
                        s.last_update = Instant::now();
                        s.has_reading = true;
                    }
                }));
                std::thread::sleep(Duration::from_millis(1000));
            }
        });
    }

    // CPU load + RAM + per-core temps poller (2s cadence)
    {
        let shared = shared.clone();
        let driver = nct.driver();
        let tel = tel.clone();
        std::thread::spawn(move || sys_poller(shared, driver, tel));
    }

    // the control loop: GUI process is now the daemon
    let pulse: Arc<Mutex<Option<(usize, Instant)>>> = Arc::new(Mutex::new(None));
    {
        let (nct, shared, cfg, ovr, pulse) = (
            nct.clone(),
            shared.clone(),
            cfg.clone(),
            ovr.clone(),
            pulse.clone(),
        );
        let tel = tel.clone();
        std::thread::spawn(move || control_loop(nct, shared, cfg, ovr, pulse, tel));
    }

    // ---- lights: the board's ENE 6k7750 ARGB controller ----
    // A machine without `fantune-rgb.json` is never touched — the profile file
    // *is* the consent to drive the lights — but the panel always says which of
    // the two states this is.
    let rgb_engine: Arc<Mutex<Option<RgbEngine>>> = Arc::new(Mutex::new(None));
    let mut rgb_note =
        i18n::tr("未接管：还没有 fantune-rgb.json（用 rgb-tool init 建立）").to_string();
    {
        let (prof, warn) = RgbProfile::load();
        if let Some(w) = &warn {
            glog(&format!("rgb: {w}"));
            rgb_note = w.clone();
        }
        if let Some(p) = prof {
            match RgbEngine::open(p) {
                Ok(e) => {
                    glog(&format!(
                        "rgb: {} · {} 段 · {} fps 上限 · 退出后{}",
                        e.path(),
                        e.profile().segments.len(),
                        e.profile().max_fps(),
                        if e.profile().keep_on_exit { "keep colours" } else { "hand back to board" }
                    ));
                    rgb_note = i18n::trf(
                        "已接管 · {} 段",
                        &[&e.profile().segments.len()],
                    );
                    *rgb_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                }
                Err(e) => {
                    glog(&format!("rgb: controller unavailable: {e}"));
                    rgb_note = i18n::trf("控制器不可用：{}", &[&e]);
                }
            }
        }
    }
    {
        // Render loop. Temperature strategies change slowly and the engine
        // writes only when a colour actually moved, so the steady state is zero
        // USB traffic; the fps cap only matters for animated strategies (every
        // changed write costs ~3.4 ms of control transfers).
        let rgb_engine = rgb_engine.clone();
        let shared = shared.clone();
        let cfg = cfg.clone();
        let ovr = ovr.clone();
        let tel = tel.clone();
        std::thread::spawn(move || loop {
            let interval = {
                let g = rgb_engine.lock().unwrap_or_else(|e| e.into_inner());
                g.as_ref()
                    .map(|e| e.profile().tick_interval())
                    .unwrap_or(Duration::from_millis(1000))
            };
            std::thread::sleep(interval);
            let yielded = rgb_yield_sentinel_path().exists();
            let inputs = rgb_inputs(&shared, &cfg, &ovr, &tel);
            let mut g = rgb_engine.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(eng) = g.as_mut() {
                // Suspended (lights handed to the board) and hard-down (write
                // circuit breaker tripped) are explicit "do not touch" states:
                // re-taking the device or hammering apply() here would undo the
                // user's decision or flood the log every tick.
                if eng.is_suspended() || eng.is_failed_hard() {
                    // nothing to do until resume()/recover()
                } else if yielded {
                    // Calibration in progress: hold nothing, render nothing.
                    if eng.holds_device() {
                        eng.yield_device();
                        glog("rgb: controller handed to the calibration tool");
                    }
                } else {
                    if !eng.holds_device() {
                        match eng.take_device() {
                            Ok(()) => glog("rgb: controller taken back after calibration"),
                            Err(e) => glog(&format!("rgb: take_device failed: {e}")),
                        }
                    }
                    if eng.profile().enabled {
                        if let Err(e) = eng.apply(&inputs, Instant::now()) {
                            glog(&format!("rgb write failed: {e}"));
                        }
                    }
                }
            }
        });
    }

    // the Arc is moved into the App shell; keep one for the exit path
    let rgb_exit = rgb_engine.clone();
    let cfg_exit = cfg.clone();
    // set whenever the panel changes the light profile; the exit path saves it
    // in case the 500 ms debounce had not fired yet
    let rgb_profile_dirty = Arc::new(AtomicBool::new(false));
    let rgb_profile_dirty_exit = rgb_profile_dirty.clone();
    // hidden state drives the repaint cadence; shared with the tray thread
    let hidden = Arc::new(AtomicBool::new(minimized));
    // set by the maintenance sentinel; checked after run_native to skip the
    // exit-time config save
    let maintenance_exit = Arc::new(AtomicBool::new(false));
    let maintenance_exit_exit = maintenance_exit.clone();
    // set by the tray quit path so update()'s X-intercept lets that close
    // through (and the exit-time behaviour below stays a normal exit)
    let user_quit = Arc::new(AtomicBool::new(false));
    // profile switch requests routed from the tray thread into the UI frame
    let profile_req = Arc::new(AtomicU8::new(255));

    // Latest egui context of the currently running render attempt. Threads
    // started once for the process lifetime (tray, sentinel watcher) look it
    // up on every event instead of capturing one attempt's context — a render
    // fallback replaces the context and the old clone would address a dead
    // event loop.
    let ctx_slot: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));

    // Tray icon and its menu/click pumps are long-lived: created once, before
    // the renderer attempts, so a failed backend cannot duplicate them.
    match create_tray(
        ctx_slot.clone(),
        nct.clone(),
        cfg.clone(),
        ovr.clone(),
        hidden.clone(),
        user_quit.clone(),
        profile_req.clone(),
    ) {
        Ok(()) => glog("tray icon created"),
        Err(e) => {
            glog(&format!("tray unavailable: {e}"));
            eprintln!("[tray] unavailable: {e}");
        }
    }

    // Maintenance-sentinel watcher, also process-lifetime. The check inside
    // update() only runs while frames render — and a hidden or minimized
    // window gets no redraw events from winit, so the request file used to sit
    // there ignored (a stuck exe blocks every rebuild). This thread owns the
    // exit: it wakes the window first (frames flow again, which also lets
    // pending viewport commands apply), then closes through the normal path.
    {
        let ctx_watch = ctx_slot.clone();
        let maint_flag = maintenance_exit.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(600));
            // "show panel" request: the tray-click path without a mouse — the
            // watcher runs on its own thread, so it can raise the panel even
            // while the window is hidden and produces no frames
            let show_req = gui_show_sentinel_path();
            if show_req.exists() {
                let _ = std::fs::remove_file(&show_req);
                glog("show request (watcher) — raising the panel");
                wake_own_window();
                let ctx = ctx_watch.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(ctx) = ctx {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                continue;
            }
            let p = gui_stop_sentinel_path();
            if !p.exists() {
                continue;
            }
            let _ = std::fs::remove_file(&p);
            maint_flag.store(true, Ordering::Relaxed);
            glog("stop request (watcher) — waking the window for a graceful exit");
            wake_own_window();
            let ctx = ctx_watch.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(ctx) = ctx {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            // The process is exiting: stop polling rather than spinning in a
            // close loop after the close command has been delivered.
            break;
        });
    }

    let seed = AppSeed {
        cfg: cfg.clone(),
        ovr: ovr.clone(),
        shared: shared.clone(),
        nct: nct.clone(),
        tel: tel.clone(),
        hidden,
        maintenance_exit,
        user_quit,
        profile_req,
        pulse,
        rgb: rgb_engine.clone(),
        rgb_note,
        rgb_profile_dirty,
        ctx_slot,
        start_hidden: minimized,
    };

    glog("threads spawned, entering eframe");
    let auto_renderer = renderer_pref.is_empty();
    let order = renderer_order(&renderer_pref);
    let mut result: Result<(), String> = Err("no renderer attempted".into());
    let mut chosen: Option<eframe::Renderer> = None;
    for (idx, renderer) in order.iter().enumerate() {
        let label = renderer_name(*renderer);
        glog(&format!(
            "renderer: {label}{}",
            match *renderer {
                eframe::Renderer::Wgpu => " (DirectX/Vulkan)",
                eframe::Renderer::Glow => " (OpenGL)",
            }
        ));
        // A fresh App shell per attempt: the hardware session and every
        // long-lived thread live outside and are shared through `seed`.
        let seed = seed.clone();
        let attempt = eframe::run_native(
            "fan-tune",
            eframe::NativeOptions {
                viewport: {
                    // The starting size only has to survive the first frame:
                    // `App::fit_window` then sizes the panel to the monitor's
                    // work area. Deriving the size here from a guessed
                    // points-per-pixel is what produced an 81 %-of-the-screen
                    // window (the "UI is too small" report): the guess ignored
                    // the real DPI, so the panel opened at 1179x672 points
                    // instead of filling 2560x1516 pixels, and `with_maximized`
                    // never overrode an explicit inner size.
                    egui::ViewportBuilder::default()
                        .with_inner_size([1100.0, 700.0])
                        .with_min_inner_size([820.0, 560.0])
                        .with_title(i18n::tr("fan-tune · 风扇调校"))
                        // autostart ("tray" mode): no window, tray icon only
                        .with_visible(!minimized)
                },
                renderer: *renderer,
                ..Default::default()
            },
            Box::new(move |cc| {
                setup_fonts(&cc.egui_ctx);
                // Restore the saved palette before the first frame so the very
                // first paint is already in the user's theme.
                {
                    let saved = seed.cfg.lock().unwrap_or_else(|e| e.into_inner()).ui_theme.clone();
                    if !saved.is_empty() {
                        theme::set_theme(&saved);
                    }
                }
                setup_style(&cc.egui_ctx);
                apply_ui_scale(
                    &cc.egui_ctx,
                    seed.cfg.lock().unwrap_or_else(|e| e.into_inner()).ui_scale,
                );
                *seed.ctx_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(cc.egui_ctx.clone());
                Ok(Box::new(App::from_seed(seed)))
            }),
        )
        .map_err(|e| e.to_string());
        match attempt {
            Ok(()) => {
                result = Ok(());
                chosen = Some(*renderer);
                break;
            }
            Err(e) => {
                if let Some(next) = order.get(idx + 1) {
                    glog(&format!(
                        "renderer {label} failed: {e} — trying {}",
                        renderer_name(*next)
                    ));
                } else {
                    glog(&format!("renderer {label} failed: {e}"));
                }
                result = Err(e);
            }
        }
    }
    // Remember the backend that actually came up when the config said "auto"
    // (""), so the next launch goes straight there. An explicit "glow"/"wgpu"
    // is the user's choice and is never rewritten, even if it fell back.
    if auto_renderer {
        if let Some(r) = chosen {
            let label = renderer_name(r);
            let mut c = cfg.lock().unwrap_or_else(|e| e.into_inner());
            if c.renderer != label {
                c.renderer = label.to_string();
                match c.save() {
                    Ok(()) => glog(&format!("renderer choice saved: {label}")),
                    Err(e) => glog(&format!("could not persist renderer choice: {e}")),
                }
            }
        }
    }

    // ---- handover: persist state, let the successor carry on ----
    // A maintenance stop is different on purpose: the maintainer is taking
    // over (usually to replace the exe on disk), so NO successor is spawned —
    // otherwise the app folder would stay locked forever. A normal exit hands
    // control to a spawned successor with an overlapping device handle.
    let maint = maintenance_exit_exit.load(Ordering::Relaxed);
    // Lights first: the profile decides whether they keep their colours (the
    // controller holds them) or go back to the board's own effect.
    if let Ok(mut g) = rgb_exit.lock() {
        if let Some(eng) = g.as_mut() {
            // An edit still inside the panel's 500 ms save debounce must reach
            // disk before shutdown — the debounce only flushes while update()
            // keeps running.
            if !maint && rgb_profile_dirty_exit.load(Ordering::Relaxed) {
                let prof = eng.profile().clone();
                match prof.save() {
                    Ok(()) => glog(&format!(
                        "rgb profile saved on exit: fps {:.1} · brightness {:.2} · saturation {:.2} · {} segments",
                        prof.max_fps,
                        prof.style.brightness,
                        prof.style.saturation,
                        prof.segments.len()
                    )),
                    Err(e) => glog(&format!("rgb profile save failed on exit: {e}")),
                }
            }
            eng.shutdown();
        }
    }
    if !maint {
        if let Ok(c) = cfg_exit.lock() {
            if let Err(e) = c.save() {
                glog(&format!("config save failed on exit: {e}"));
            }
        }
    } else {
        glog("maintenance exit — config untouched, no successor spawned");
    }
    release_singleton(singleton);
    // A GUI that never came up (run_native errored immediately, e.g. OpenGL
    // 2.0+ missing on the display adapter) must NOT respawn a tray successor:
    // that successor needs the very same GUI backend and would die the same
    // way, relaunching forever — each round toggling the fans between our
    // takeover and the board default. Hand the fans to the headless daemon
    // instead; the next healthy GUI launch takes them back as usual.
    let gui_dead = result.is_err();
    let successor = if maint {
        false
    } else if gui_dead {
        if let Err(ref e) = result {
            glog(&format!(
                "GUI backend unavailable ({e}) — headless daemon takes the fans"
            ));
        }
        start_successor("daemon", &[])
    } else {
        start_successor("tray", &[])
    };
    if successor {
        glog("successor launched — holding the device 8s for a clean overlap");
        std::thread::sleep(Duration::from_millis(8000));
    }
    if gui_dead && successor {
        // The fans are safe with the daemon, so this is NOT a failure the
        // task's RestartOnFailure should retry: exit 0, or the scheduler
        // would spawn three more GUI rounds that each fling the fans again.
        std::process::exit(0);
    }
    if !maint && !successor {
        // Neither the direct spawn nor the scheduled task could start a
        // successor: report failure so RestartOnFailure gets its chance.
        glog("no successor could be launched — exiting with failure");
        return Err(result
            .err()
            .unwrap_or_else(|| "no successor could be launched on exit".to_string()));
    }
    result
}

/// Config `language` -> effective UI language: `"zh"` / `"en"` force one,
/// anything else (including the default `""`) follows Windows' UI language.
pub fn effective_lang(cfg: &AppConfig) -> i18n::Lang {
    i18n::lang_for_code(&cfg.language)
}

/// Renderer attempt order from the config preference: `"glow"` → Glow then
/// Wgpu; `""` (auto) and `"wgpu"` → Wgpu then Glow.
fn renderer_order(pref: &str) -> [eframe::Renderer; 2] {
    if pref == "glow" {
        [eframe::Renderer::Glow, eframe::Renderer::Wgpu]
    } else {
        [eframe::Renderer::Wgpu, eframe::Renderer::Glow]
    }
}

fn renderer_name(r: eframe::Renderer) -> &'static str {
    match r {
        eframe::Renderer::Wgpu => "wgpu",
        eframe::Renderer::Glow => "glow",
    }
}

fn setup_fonts(ctx: &egui::Context) {
    // Geist Mono (embedded, OFL) leads every family; a system CJK face is
    // appended as fallback because Geist Mono has no Han coverage.
    theme::install_fonts(ctx);
    if !theme::cjk_font_found() {
        glog("no CJK system font found — Chinese text will render as boxes");
    }
}

fn setup_style(ctx: &egui::Context) {
    // Everything visual (palette, zero radius, hairlines, mono type scale)
    // lives in the token layer — see `theme::install_style`.
    theme::install_style(ctx);
}

/// Primary-screen size in the coordinates this process actually draws in.
///
/// `GetSystemMetrics` is virtualisation-aware (it answers 1463x914 for a
/// 1463x914 desktop area even on a 2560x1600 panel), which is exactly what the
/// window manager will honour, so it is the right basis for "will this fit?".
/// Physical work area (taskbar excluded) of the monitor our panel sits on,
/// plus the height the window frame adds above the client area.
///
/// The panel must fill this area: winit's maximized request did not stick on
/// this machine — Windows reported the window as maximized while it covered
/// only 81 % of the work area, because the explicit initial inner size won.
/// Sizing the panel from the work area it actually has is the only reliable
/// way to get a full-screen window here.
fn panel_work_area() -> Option<(egui::Rect, f32)> {
    type Hwnd = *mut core::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn MonitorFromWindow(h: Hwnd, flags: u32) -> Hwnd;
        fn GetMonitorInfoW(monitor: Hwnd, info: *mut MonitorInfo) -> i32;
        fn GetClientRect(h: Hwnd, r: *mut WinRect) -> i32;
        fn GetWindowRect(h: Hwnd, r: *mut WinRect) -> i32;
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        monitor: WinRect,
        work: WinRect,
        flags: u32,
    }
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    let h = find_gui_window(std::process::id());
    if h.is_null() {
        return None;
    }
    let monitor = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let mut info = MonitorInfo {
        cb_size: std::mem::size_of::<MonitorInfo>() as u32,
        monitor: WinRect::default(),
        work: WinRect::default(),
        flags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let (mut win, mut client) = (WinRect::default(), WinRect::default());
    let frame_h = if unsafe { GetWindowRect(h, &mut win) } != 0
        && unsafe { GetClientRect(h, &mut client) } != 0
    {
        ((win.bottom - win.top) - (client.bottom - client.top)).max(0) as f32
    } else {
        0.0
    };
    let work = egui::Rect::from_min_max(
        egui::pos2(info.work.left as f32, info.work.top as f32),
        egui::pos2(info.work.right as f32, info.work.bottom as f32),
    );
    Some((work, frame_h))
}

/// Global UI zoom.
///
/// The OS already applies its own DPI factor (`native_pixels_per_point`), and
/// `scale` is the user's zoom on top — which is how egui defines it
/// (`native_pixels_per_point * zoom`). On a 175 % display the default 1.0 zoom
/// gives 1.75, the size Windows intends text to be. Forcing an absolute factor
/// here shrank everything to ~57 % and read as "the UI is tiny"; the space for
/// the stage comes from filling the work area (`App::fit_window`), not from
/// shrinking the type.
fn apply_ui_scale(ctx: &egui::Context, scale: f32) {
    let native = ctx.native_pixels_per_point().unwrap_or(1.0).max(0.1);
    ctx.set_pixels_per_point(native * scale.clamp(0.6, 2.5));
}

// ---------- system tray ----------

fn tray_icon_rgba(size: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; size * size * 4];
    let cx = (size as f32 - 1.0) / 2.0;
    let cy = cx;
    let accent = [88u8, 166, 255];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            let i = (y * size + x) * 4;
            let hit = if d < size as f32 * 0.16 {
                true // hub
            } else {
                // three blades at 120° apart
                let mut ang = dy.atan2(dx).to_degrees() + 90.0;
                if ang < 0.0 {
                    ang += 360.0;
                }
                let sector = ang % 120.0;
                d < size as f32 * 0.44 && sector > 50.0 && sector < 70.0
            };
            if hit {
                rgba[i] = accent[0];
                rgba[i + 1] = accent[1];
                rgba[i + 2] = accent[2];
                rgba[i + 3] = 255;
            }
        }
    }
    rgba
}

fn create_tray(
    ctx_slot: Arc<Mutex<Option<egui::Context>>>,
    nct: Arc<Chip>,
    cfg: Arc<Mutex<AppConfig>>,
    ovr: Arc<Mutex<FanOverride>>,
    hidden: Arc<AtomicBool>,
    user_quit: Arc<AtomicBool>,
    profile_req: Arc<AtomicU8>,
) -> Result<(), String> {
    use tray_icon::menu::{Menu, MenuItem};
    use tray_icon::{Icon, TrayIconBuilder};

    // UIPI: explorer runs at medium integrity, this process is elevated. The
    // shell's tray notifications (the private WM_USER callback below and the
    // TaskbarCreated broadcast) are user-range messages and are silently
    // dropped for a high-integrity window unless the process explicitly
    // allows them — the icon draws, but clicks and menus do nothing, which
    // is exactly the "tray does not respond" symptom. Allow both.
    {
        #[link(name = "user32")]
        extern "system" {
            fn ChangeWindowMessageFilter(message: u32, dw_flag: u32) -> i32;
            fn RegisterWindowMessageW(s: *const u16) -> u32;
        }
        const MSGFLT_ADD: u32 = 1;
        // private callback message used by tray-icon 0.14 (pinned in Cargo.lock)
        const WM_USER_TRAYICON: u32 = 6002;
        unsafe {
            let a = ChangeWindowMessageFilter(WM_USER_TRAYICON, MSGFLT_ADD);
            let mut s: Vec<u16> = "TaskbarCreated".encode_utf16().collect();
            s.push(0);
            let m = RegisterWindowMessageW(s.as_ptr());
            let b = if m != 0 { ChangeWindowMessageFilter(m, MSGFLT_ADD) } else { 0 };
            glog(&format!("tray UIPI filter: callback={a} taskbar_created={b}"));
        }
    }

    let icon = Icon::from_rgba(tray_icon_rgba(32), 32, 32).map_err(|e| e.to_string())?;
    let menu = Menu::new();
    menu.append(&MenuItem::with_id("show", i18n::tr("显示面板"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("boost", i18n::tr("全速散热 (100%)"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("quiet", i18n::tr("静音模式 (40%)"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&tray_icon::menu::PredefinedMenuItem::separator())
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("profile_std", i18n::tr("模式：标准"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("profile_game", i18n::tr("模式：游戏（增强散热）"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("profile_srv", i18n::tr("模式：服务器（固定转速）"), true, None))
        .map_err(|e| e.to_string())?;
    menu.append(&tray_icon::menu::PredefinedMenuItem::separator())
        .map_err(|e| e.to_string())?;
    menu.append(&MenuItem::with_id("quit", i18n::tr("退出（后台守护自动接管）"), true, None))
        .map_err(|e| e.to_string())?;

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(i18n::tr("fan-tune · 风扇调校 · 点击显示面板"))
        .with_icon(icon)
        .build()
        .map_err(|e| e.to_string())?;
    std::mem::forget(_tray); // keep tray alive for process lifetime

    // Event pumps. tray-icon 0.14 on Windows delivers events through its own
    // (hidden) message window; polling with try_recv() misses them — the tray
    // then looks dead (click → nothing happens, and with the window hidden
    // there is no way back to the panel). Block on each receiver on its own
    // thread instead. The egui context is looked up from `ctx_slot` per event:
    // a renderer fallback replaces it and a captured clone would address a
    // dead event loop.
    let send_show = |slot: &Arc<Mutex<Option<egui::Context>>>| {
        let ctx = slot.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(ctx) = ctx {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    };
    let ctx_icon = ctx_slot.clone();
    let hidden_icon = hidden.clone();
    std::thread::spawn(move || loop {
        match tray_icon::TrayIconEvent::receiver().recv() {
            Ok(ev) => {
                if matches!(
                    ev,
                    tray_icon::TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    }
                ) {
                    glog("tray click — showing panel");
                    hidden_icon.store(false, Ordering::Relaxed);
                    // win32 wake first: while the window is hidden/minimized
                    // the queued egui commands below would not be applied
                    // (no frames run), so the OS-level show is what actually
                    // brings the panel back
                    wake_own_window();
                    send_show(&ctx_icon);
                }
            }
            Err(_) => break,
        }
    });
    let ctx_menu = ctx_slot.clone();
    let ctx_quit = ctx_slot.clone();
    let show_window = move || {
        hidden.store(false, Ordering::Relaxed);
        wake_own_window();
        send_show(&ctx_menu);
    };
    std::thread::spawn(move || {
        let set_all = |duty: f32| {
            let skip: Vec<bool> = cfg
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .channels
                .iter()
                .map(|ch| !ch.managed() || ch.protected)
                .collect();
            for i in 0..nct.fan_count() {
                if skip.get(i).copied().unwrap_or(false) {
                    continue; // pump / enabled:false is not a one-click target; a laptop-locked channel is unwriteable — same rule as the control loop
                }
                let _ = nct.set_duty_pct(i, duty);
            }
        };
        loop {
            match tray_icon::menu::MenuEvent::receiver().recv() {
                Ok(ev) => match ev.id().0.as_str() {
                    "show" => {
                        glog("tray menu: show");
                        show_window();
                    }
                    "boost" => {
                        if let Ok(mut o) = ovr.lock() {
                            *o = FanOverride::Full;
                        }
                        set_all(FULL_DUTY);
                    }
                    "quiet" => {
                        if let Ok(mut o) = ovr.lock() {
                            *o = FanOverride::Quiet;
                        }
                        set_all(QUIET_DUTY);
                    }
                    "profile_std" => {
                        profile_req.store(0, Ordering::Relaxed);
                    }
                    "profile_game" => {
                        profile_req.store(1, Ordering::Relaxed);
                    }
                    "profile_srv" => {
                        profile_req.store(2, Ordering::Relaxed);
                    }
                    // normal exit path: run_native returns → config saved →
                    // tray successor started by start_successor(). The X button
                    // is intercepted in update() and only hides the window, so
                    // this menu item is the way to actually stop the app.
                    "quit" => {
                        glog("tray quit — exiting, daemon takes over");
                        user_quit.store(true, Ordering::Relaxed);
                        // A hidden/minimized window runs no frames, so a queued
                        // Close alone would sit unapplied forever; wake it first.
                        wake_own_window();
                        let ctx = ctx_quit.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if let Some(ctx) = ctx {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                    _ => {}
                },
                Err(_) => break,
            }
        }
    });
    Ok(())
}

// ---------- vector icons (hand-drawn, no font needed) ----------





/// Per-channel sampling used for the conservative "空接口" mark (A2):
/// count every fresh sensor reading; a channel is only marked empty when
/// it has 60+ samples, never showed a single rotation, and was actually
/// driven at >= 40% duty at least once during the window.
#[derive(Default, Clone, Copy)]
struct ChanSample {
    last_update: Option<Instant>,
    samples: u32,
    max_rpm: f32,
    peak_duty: f32,
}

impl ChanSample {
    #[allow(dead_code)]
    fn empty_channel(&self) -> bool {
        self.samples >= 60 && self.max_rpm <= 0.0 && self.peak_duty >= 40.0
    }
}

/// The centre stage. Everything else (HUD, readouts, sensor rail, status bar)
/// stays put, so switching views never costs you the live context.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Channels,
    Curve,
    Lights,
    Appearance,
}

impl View {
    /// `(view, index, label)` — the index is the zero-padded tab number the
    /// reference theme puts in front of every view name.
    fn all() -> [(View, &'static str, &'static str); 4] {
        [
            (View::Channels, "01", i18n::tr("通道")),
            (View::Curve, "02", i18n::tr("曲线")),
            (View::Lights, "03", i18n::tr("灯效")),
            (View::Appearance, "04", i18n::tr("外观")),
        ]
    }

    /// Latin name for the status bar (the tab itself is Chinese).
    #[allow(dead_code)]
    fn label(self) -> &'static str {
        match self {
            View::Channels => "CHANNELS",
            View::Curve => "CURVE",
            View::Lights => "LIGHTS",
            View::Appearance => "STYLE",
        }
    }
}

/// Local wall clock, formatted the way the reference header does: `17:12:19`
/// over `TUE · 08 OCT 2025`.
fn clock_strings() -> (String, String) {
    const DOW: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    const MON: [&str; 12] = [
        "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
    ];
    let (days, tod) = crate::local_time_parts();
    let (y, m, d) = crate::civil_from_days(days);
    let dow = DOW[(days + 4).rem_euclid(7) as usize]; // 1970-01-01 was a Thursday
    let mon = MON[(m.clamp(1, 12) - 1) as usize];
    (
        format!("{:02}:{:02}:{:02}", tod / 3600, (tod % 3600) / 60, tod % 60),
        format!("{dow} · {d:02} {mon} {y}"),
    )
}

/// Process-lifetime state shared with every render-attempt App shell. All
/// fields are cheap handles (Arcs, a Telemetry clone, a String), so a renderer
/// fallback rebuilds only the UI-local scratch state and never the hardware
/// session or its threads.
#[derive(Clone)]
struct AppSeed {
    cfg: Arc<Mutex<AppConfig>>,
    /// Launched in tray/autostart mode: eframe shows the window after the
    /// first painted frame, so the first update() has to put it back.
    start_hidden: bool,
    ovr: Arc<Mutex<FanOverride>>,
    shared: Arc<Mutex<Shared>>,
    nct: Arc<Chip>,
    tel: Telemetry,
    hidden: Arc<AtomicBool>,
    maintenance_exit: Arc<AtomicBool>,
    user_quit: Arc<AtomicBool>,
    profile_req: Arc<AtomicU8>,
    pulse: Arc<Mutex<Option<(usize, Instant)>>>,
    rgb: Arc<Mutex<Option<RgbEngine>>>,
    rgb_note: String,
    /// set whenever the RGB panel edits the profile; flushed by the debounce
    /// and (as a safety net) by the exit path
    rgb_profile_dirty: Arc<AtomicBool>,
    ctx_slot: Arc<Mutex<Option<egui::Context>>>,
}

/// A short-lock snapshot of the light engine for one panel frame. Rendering
/// only reads this; mutations are queued as [`RgbAction`]s and applied after
/// the panel closes, so the RGB write thread is never starved for a frame.
struct RgbSnap {
    profile: RgbProfile,
    holds_device: bool,
    suspended: bool,
    failed_hard: bool,
    last_error: Option<String>,
    writes: u64,
    missing: Vec<String>,
}

enum RgbAction {
    Yielded(bool),
    Release,
    Resume,
    Recover,
    Pulse(usize),
}

// Curve plot axes — one definition shared by the drawing code and the pure
// hit-test helpers below.
const CURVE_T_MIN: f32 = 20.0;
const CURVE_T_MAX: f32 = 95.0;
const CURVE_D_MIN: f32 = 0.0;
const CURVE_D_MAX: f32 = 100.0;
/// Pointer radius (points) that counts as "on" a control point.
const CURVE_HIT_RADIUS: f32 = 10.0;

/// Plot-pixel position of a `[temp °C, duty %]` control point.
fn curve_point_px(p: [f32; 2], rect: egui::Rect) -> egui::Pos2 {
    let x = rect.left()
        + (p[0].clamp(CURVE_T_MIN, CURVE_T_MAX) - CURVE_T_MIN)
            / (CURVE_T_MAX - CURVE_T_MIN)
            * rect.width();
    let y = rect.bottom()
        - (p[1].clamp(CURVE_D_MIN, CURVE_D_MAX) - CURVE_D_MIN)
            / (CURVE_D_MAX - CURVE_D_MIN)
            * rect.height();
    egui::pos2(x, y)
}

/// `[temp, duty]` for a pointer position over the plot, clamped to the axes.
fn curve_value_from_pointer(pos: egui::Pos2, rect: egui::Rect) -> [f32; 2] {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return [CURVE_T_MIN, CURVE_D_MIN];
    }
    let t = (CURVE_T_MIN + (pos.x - rect.left()) / rect.width() * (CURVE_T_MAX - CURVE_T_MIN))
        .clamp(CURVE_T_MIN, CURVE_T_MAX);
    let d = (CURVE_D_MIN + (rect.bottom() - pos.y) / rect.height() * (CURVE_D_MAX - CURVE_D_MIN))
        .clamp(CURVE_D_MIN, CURVE_D_MAX);
    [t, d]
}

/// The single point a drag starting at `pointer` should grab: the nearest
/// control point within `radius` pixels, or `None` when the drag started on
/// empty plot area. Called only on `drag_started`, so passing near another
/// point mid-drag cannot hijack the drag.
fn pick_drag_point(
    points: &[[f32; 2]],
    pointer: egui::Pos2,
    rect: egui::Rect,
    radius: f32,
) -> Option<usize> {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    let mut best: Option<(usize, f32)> = None;
    for (i, p) in points.iter().enumerate() {
        let d = pointer.distance(curve_point_px(*p, rect));
        if d <= radius && best.map_or(true, |(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| i)
}

/// The drag target after deleting point `deleted` on channel `ch`: deleting
/// the edited point — or any point before it, which shifts the index — drops
/// the lock; deleting a later point leaves it valid.
fn curve_edit_after_delete(
    edit: Option<(usize, usize)>,
    ch: usize,
    deleted: usize,
) -> Option<(usize, usize)> {
    edit.filter(|(ech, epi)| !(*ech == ch && deleted <= *epi))
}

pub struct App {
    start_hidden: bool,
    cfg: Arc<Mutex<AppConfig>>,
    ovr: Arc<Mutex<FanOverride>>,
    shared: Arc<Mutex<Shared>>,
    nct: Arc<Chip>,
    /// Telemetry hub (GPU / drives / CPU power pollers), read per frame
    tel: Telemetry,
    /// Where long-lived helper threads find this render attempt's egui context
    ctx_slot: Arc<Mutex<Option<egui::Context>>>,
    selected_fan: usize,
    /// Whether the selected channel's advanced settings are expanded. One
    /// channel at a time, so the rack stays a one-glance instrument.
    detail_open: bool,
    curve_edit: Option<(usize, usize)>,
    /// which stage the centre panel is showing
    view: View,
    /// view-change fade start (only while animating, 160 ms)
    scan_at: Option<Instant>,
    /// analytic flow impulse, injected on duty command / RPM change and
    /// exponentially decayed with stable_dt; drives the 24 streamlines
    core_impulse: f32,
    /// last observed command duty and measured RPM for impulse detection
    core_last_cmd: f32,
    core_last_rpm: f32,
    /// eased display duty for the hero number and handle (self-managed so
    /// egui's animate_value_with_time never breaks the 1 fps background rule)
    core_display_duty: f32,
    /// WGSL/CPU shader time, advanced only while `animating`
    core_time: f32,
    window_fitted: bool,
    /// frames spent trying to fill the monitor's work area (see `fit_window`)
    fit_tries: u32,
    /// (message, shown_at) — transient action feedback
    toast: Option<(String, Instant)>,
    /// per-channel sampling for the "空接口" mark
    chan_stats: Vec<ChanSample>,
    /// inline rename in progress: (channel, draft label)
    #[allow(dead_code)]
    rename: Option<(usize, String)>,
    /// true while the window is hidden to the tray — drops the repaint
    /// cadence from 30 fps to 1 fps (the spin/animation only matters when
    /// someone is looking)
    hidden: Arc<AtomicBool>,
    /// set when the exit was requested via the maintenance sentinel: the exit
    /// must NOT write the config back (maintenance may be fixing the file on
    /// disk while this instance holds stale state in memory)
    maintenance_exit: Arc<AtomicBool>,
    /// set by the tray menu's 退出: the one path that really closes the
    /// window (the X button is intercepted and minimizes instead)
    user_quit: Arc<AtomicBool>,
    /// profile switch request from the tray menu (255 = none, 0/1/2 = profile)
    profile_req: Arc<AtomicU8>,

    /// one-shot identification pulse: (channel, until). Set by the 识别 button,
    /// honoured by the control loop, which also hands the channel back.
    pulse: Arc<Mutex<Option<(usize, Instant)>>>,
    /// Animation clock for the spinning icons. It only advances while the panel
    /// is visible AND focused — a frozen clock means a tray panel or a window
    /// sitting behind another app costs 1 fps instead of 30.
    spin_phase: f32,
    /// Recent duty trace per channel (one sample per sensor tick, ~48 samples
    /// ≈ 96 s) — the raw material for the per-card sparkline.
    duty_hist: Vec<std::collections::VecDeque<f32>>,
    /// The board's light controller, when this machine has a light profile.
    /// `None` = never opened (no `fantune-rgb.json`) or unavailable; `rgb_note`
    /// says which, for the panel.
    rgb: Arc<Mutex<Option<RgbEngine>>>,
    rgb_note: String,
    /// See [`AppSeed::rgb_profile_dirty`].
    rgb_profile_dirty: Arc<AtomicBool>,
    /// When the debounced RGB profile save is due (None = nothing pending).
    rgb_save_at: Option<Instant>,
    /// Cached result of `rgb_yield_sentinel_path().exists()` — checked at most
    /// once a second instead of on every frame.
    rgb_sentinel: Option<(bool, Instant)>,
    /// Cached whole-platform estimate, keyed by its inputs (E4).
    power_est: Option<PowerEstimateCache>,
}

impl App {
    fn from_seed(seed: AppSeed) -> App {
        App {
            cfg: seed.cfg,
            ovr: seed.ovr,
            shared: seed.shared,
            nct: seed.nct,
            tel: seed.tel,
            ctx_slot: seed.ctx_slot,
            selected_fan: 0,
            detail_open: false,
            curve_edit: None,
            view: View::Channels,
            scan_at: None,
            core_impulse: 0.0,
            core_last_cmd: 0.0,
            core_last_rpm: 0.0,
            core_display_duty: 0.0,
            core_time: 0.0,
            window_fitted: false,
            fit_tries: 0,
            toast: None,
            chan_stats: vec![ChanSample::default(); 7],
            rename: None,
            hidden: seed.hidden,
            maintenance_exit: seed.maintenance_exit,
            user_quit: seed.user_quit,
            profile_req: seed.profile_req,
            pulse: seed.pulse,
            spin_phase: 0.0,
            start_hidden: seed.start_hidden,
            duty_hist: vec![std::collections::VecDeque::new(); 7],
            rgb: seed.rgb,
            rgb_note: seed.rgb_note,
            rgb_profile_dirty: seed.rgb_profile_dirty,
            rgb_save_at: None,
            rgb_sentinel: None,
            power_est: None,
        }
    }

    fn resolve_source(&self, key: &str) -> Option<f32> {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let snap = self.tel.snapshot();
        resolve_key(key, &s.reading.temps, &snap)
    }

    /// Effective temperature of a channel: multi-source list with Max/Avg, or
    /// the legacy single `source` when the list is empty (same rule as Engine).
    fn resolve_channel(&self, c: &FanChannelConfig) -> Option<f32> {
        let keys: &[String] = if c.sources.is_empty() {
            std::slice::from_ref(&c.source)
        } else {
            &c.sources
        };
        let vals: Vec<f32> = keys.iter().filter_map(|k| self.resolve_source(k)).collect();
        if vals.is_empty() {
            return None;
        }
        Some(match c.combine {
            SourceCombine::Max => vals.iter().copied().fold(f32::NEG_INFINITY, f32::max),
            SourceCombine::Avg => vals.iter().sum::<f32>() / vals.len() as f32,
        })
    }

    fn apply_channel(&mut self, i: usize, cfg: &AppConfig) {
        let Some(c) = cfg.channels.get(i) else {
            return; // hand-edited / racing config: never index past its end
        };
        let name = channel_display_name(c);
        if !c.managed() {
            // `enabled: false` is a contract with the BIOS: nothing writes this
            // channel, including one-shot applies from the panel. The control
            // loop checks this too — this is the manual-path counterpart.
            self.toast = Some((
                i18n::trf("{}：未启用（交给 BIOS），不写入", &[&name]),
                Instant::now(),
            ));
            return;
        }
        let res = match c.mode {
            FanMode::Manual => self.nct.set_duty_pct(i, c.manual_duty),
            FanMode::Curve => match self.resolve_channel(c) {
                Some(t) => self.nct.set_duty_pct(i, eval_curve(&c.points, t)),
                None => {
                    self.toast = Some((
                        i18n::trf("{}：温度源无读数", &[&name]),
                        Instant::now(),
                    ));
                    return;
                }
            },
            // Budget is a closed loop: it needs the engine's persistent state
            // (the previous duty to nudge from), so the control loop takes it
            // over on the next tick instead of a one-shot write here.
            FanMode::Budget => {
                let budget = cfg.channels[i].budget_c;
                self.toast = Some((
                    i18n::trf(
                        "{}：预算 {}°C，由控制循环调节（下个周期生效）",
                        &[&name, &format!("{budget:.0}")],
                    ),
                    Instant::now(),
                ));
                return;
            }
            FanMode::Auto => return,
        };
        let duty_now = match c.mode {
            FanMode::Manual => c.manual_duty,
            _ => eval_curve(&c.points, self.resolve_channel(c).unwrap_or(0.0)),
        };
        self.toast = Some((
            match res {
                Ok(()) => i18n::trf("已写入 {} → {}%", &[&name, &format!("{duty_now:.0}")]),
                Err(e) => i18n::trf("{} 写入失败：{}", &[&name, &e]),
            },
            Instant::now(),
        ));
    }

    fn restore_all_auto(&mut self, cfg: &mut AppConfig, ovr: &mut FanOverride) {
        let mut restored = 0;
        // bounded by both the chip's fan count and the config: a short config
        // used to index past its own end here
        for i in 0..self.nct.fan_count().min(cfg.channels.len()) {
            if self.nct.restore_auto(i) {
                restored += 1;
            }
            cfg.channels[i].mode = FanMode::Auto;
        }
        *ovr = FanOverride::None;
        // Restore is an explicit user intent, so it also clears any override a
        // tray-menu click may have set since the frame started.
        *self.ovr.lock().unwrap_or_else(|e| e.into_inner()) = FanOverride::None;
        let msg = if restored > 0 {
            i18n::trf("已恢复 {} 个通道的 BIOS 自动控制", &[&restored])
        } else {
            i18n::tr("本会话未接管过任何通道").to_string()
        };
        self.toast = Some((save_toast(cfg, msg), Instant::now()));
    }

    /// Sensor keys the light strategies may follow — bare board-sensor names
    /// (`PECI_0 (CPU)`, …) plus `gpu:i` / `nvme:i`, exactly the key space
    /// [`rgb_inputs`] feeds the effects. Only keys that have a reading right
    /// now are offered, matching what `Inputs::temp` can actually resolve.
    fn rgb_sensor_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        let snap = self.tel.snapshot();
        if let Ok(s) = self.shared.lock() {
            keys.extend(s.reading.temps.iter().map(|(n, _)| n.clone()));
        }
        for (i, _, _) in &snap.gpus {
            keys.push(format!("gpu:{i}"));
        }
        for (i, _, _) in &snap.drives {
            keys.push(format!("nvme:{i}"));
        }
        keys
    }

    /// Cached check for the RGB yield sentinel: the file is external state, so
    /// one `exists()` per second is plenty and keeps a syscall out of the
    /// per-frame path.
    fn rgb_sentinel_present(&mut self) -> bool {
        let now = Instant::now();
        if let Some((v, at)) = self.rgb_sentinel {
            if now.duration_since(at) < Duration::from_secs(1) {
                return v;
            }
        }
        let v = rgb_yield_sentinel_path().exists();
        self.rgb_sentinel = Some((v, now));
        v
    }

    fn rgb_sentinel_set(&mut self, present: bool) {
        self.rgb_sentinel = Some((present, Instant::now()));
    }

    /// Persist the current light profile (called when the panel's debounce
    /// expires and — via the dirty flag — on exit). Holds the engine lock only
    /// long enough to clone the profile; the atomic file write happens unlocked.
    fn flush_rgb_save(&mut self) {
        let prof = {
            let g = match self.rgb.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            g.as_ref().map(|e| e.profile().clone())
        };
        let Some(prof) = prof else { return; };
        match prof.save() {
            Ok(()) => {
                glog(&format!(
                    "rgb profile saved: fps {:.1} · brightness {:.2} · saturation {:.2} · {} segments",
                    prof.max_fps,
                    prof.style.brightness,
                    prof.style.saturation,
                    prof.segments.len()
                ));
                self.rgb_profile_dirty.store(false, Ordering::Relaxed);
            }
            Err(e) => {
                self.toast = Some((i18n::trf("灯效配置保存失败：{}", &[&e]), Instant::now()));
            }
        }
    }

    /// Whole-platform estimate, recomputed only when its inputs move (CPU
    /// power stamp/value, GPU draw, drive list, RAM facts, settings). The
    /// cache hit path is allocation-free and holds no engine lock; the borrow
    /// ends after the sensor rail renders.
    #[allow(dead_code)]
    fn platform_estimate(
        &mut self,
        cfg: &AppConfig,
        snap: &TelemetrySnapshot,
        sys: &SysInfo,
        fan_count: usize,
    ) -> Option<&PlatformEstimate> {
        if !cfg.show_power_estimates {
            return None;
        }
        let key = power_estimate_key(
            system_facts(),
            sys,
            snap,
            fan_count,
            snap.cpu_power_at,
        );
        let stale = self
            .power_est
            .as_ref()
            .map_or(true, |cache| cache.key != key);
        if stale {
            let inputs = estimate_inputs(system_facts(), sys, snap, fan_count);
            let out = power::estimate_platform(&inputs);
            self.power_est = Some(PowerEstimateCache { key, out });
        }
        self.power_est.as_ref().map(|cache| &cache.out)
    }

    /// Apply a user override click against the shared current value. Returns
    /// `(old, new)`; the caller runs the immediate hardware effect.
    fn change_override(&self, choice: OverrideChoice) -> (FanOverride, FanOverride) {
        let mut g = self.ovr.lock().unwrap_or_else(|e| e.into_inner());
        let old = *g;
        let new = override_after_click(old, choice);
        *g = new;
        (old, new)
    }

    /// The light section: master switches, the global look, then one collapsible
    /// row per segment (strategy, geometry, calibration).
    /// Switch the centre stage. No decorative overlay — the fade lives in the
    /// local canvas via `Shape::with_opacity_factor` only.
    fn switch_view(&mut self, v: View, animating: bool) {
        if self.view == v {
            return;
        }
        self.view = v;
        self.scan_at = if animating { Some(Instant::now()) } else { None };
    }

    fn rgb_panel(&mut self, ui: &mut egui::Ui) {
        let keys = self.rgb_sensor_keys();
        let default_source = keys
            .iter()
            .find(|k| k.contains("PECI"))
            .cloned()
            .or_else(|| keys.first().cloned())
            // bare nct name is the canonical key space the effects resolve
            // against; the old "nct:" prefix never matched `Inputs::temp`
            .unwrap_or_else(|| "PECI_0 (CPU)".to_string());
        let note = self.rgb_note.clone();
        let fans = self.nct.fan_count();
        let sentinel_present = self.rgb_sentinel_present();
        // Snapshot the engine state under a short lock, then render the whole
        // panel unlocked: the RGB write thread must never wait on a frame.
        let snap = {
            let g = match self.rgb.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let Some(eng) = g.as_ref() else {
                theme::panel_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    theme::section(ui, i18n::tr("灯效"), Some("RGB"));
                    ui.horizontal(|ui| {
                        ui.label(theme::micro(i18n::tr("未接管"), theme::t().muted));
                        ui.label(theme::label(&note, text_dim()));
                    });
                });
                return;
            };
            RgbSnap {
                profile: eng.profile().clone(),
                holds_device: eng.holds_device(),
                suspended: eng.is_suspended(),
                failed_hard: eng.is_failed_hard(),
                last_error: eng.last_error().map(|s| s.to_string()),
                writes: eng.writes,
                missing: eng.missing.clone(),
            }
        };
        let dim = |t: &str| theme::micro(t, text_dim());
        let mut prof = snap.profile.clone();
        let mut changed = false;
        let mut toast: Option<String> = None;
        let mut actions: Vec<RgbAction> = Vec::new();

        theme::panel_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());

                theme::section(ui, i18n::tr("灯效"), Some(&format!("{:02}", prof.segments.len())));
                ui.horizontal(|ui| {
                    changed |= ui
                        .checkbox(&mut prof.enabled, theme::micro(i18n::tr("接管灯光"), theme::t().fg_soft))
                        .on_hover_text(i18n::tr("取消勾选 = 程序不再写灯(灯保持当前颜色)。校准、或换别的灯控软件时先取消"))
                        .changed();
                    // WinUSB allows one handle per interface, so the only way
                    // to let the calibration tool in is to let go of the device.
                    // The sentinel is the single source of truth: set_yielded
                    // creates/deletes it before touching the handle, otherwise
                    // the write tick re-takes the device within ~1 s.
                    // Suspended means the board owns the lights, not a
                    // calibration tool: showing "yielded" then would mislead
                    // the user into unticking a checkbox that cannot resume.
                    let mut yielded = !snap.suspended && (!snap.holds_device || sentinel_present);
                    let can_toggle = !snap.suspended && !snap.failed_hard;
                    if ui
                        .add_enabled(
                            can_toggle,
                            egui::Checkbox::new(&mut yielded, theme::micro(i18n::tr("让给校准"), theme::t().fg_soft)),
                        )
                        .on_hover_text(i18n::tr("放开控制器句柄,让 rgb-tool 校准(灯保持当前颜色);取消勾选重新接管"))
                        .changed()
                    {
                        actions.push(RgbAction::Yielded(yielded));
                    }
                    if theme::chip(ui, i18n::tr("还灯给系统"), false)
                        .on_hover_text(i18n::tr("把灯交回主板自己的灯效(重启一次也能达到同样效果)"))
                        .clicked()
                    {
                        actions.push(RgbAction::Release);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if snap.failed_hard {
                            ui.label(theme::micro(i18n::tr("写入连续失败，已停止重试"), hot()));
                            if theme::chip(ui, i18n::tr("重试"), false)
                                .on_hover_text(i18n::tr("清除连续失败状态，下一拍重新打开控制器并重试写入"))
                                .clicked()
                            {
                                actions.push(RgbAction::Recover);
                            }
                        } else if snap.suspended {
                            ui.label(theme::micro(i18n::tr("已交还给系统(主板灯效)"), warn()));
                        } else if !snap.holds_device {
                            ui.label(theme::micro(i18n::tr("控制器已让出(校准中)"), warn()));
                        } else if let Some(e) = &snap.last_error {
                            ui.label(theme::micro(e, hot()));
                        } else {
                            let mut st = i18n::trf("写入 {} 次", &[&snap.writes]);
                            if !snap.missing.is_empty() {
                                st.push_str(&i18n::trf(
                                    " · 读不到:{}",
                                    &[&snap.missing.join(i18n::tr("、"))],
                                ));
                            }
                            ui.label(theme::micro(&st, theme::t().line_dim));
                        }
                    });
                });
                if snap.suspended {
                    // Explicit hand-back is a state the user must be able to
                    // see and leave in one click.
                    ui.horizontal(|ui| {
                        ui.label(theme::micro(i18n::tr("灯已交还给系统（主板正在控制）"), warn()));
                        if theme::chip(ui, i18n::tr("恢复灯效"), false)
                            .on_hover_text(i18n::tr("取消挂起并重新打开控制器接管灯光"))
                            .clicked()
                        {
                            actions.push(RgbAction::Resume);
                        }
                    });
                }

                ui.horizontal(|ui| {
                    ui.label(dim(i18n::tr("全局")));
                    changed |= ui
                        .add(egui::Slider::new(&mut prof.style.brightness, 0.05..=1.0).text(dim(i18n::tr("亮度"))))
                        .changed();
                    changed |= ui
                        .add(egui::Slider::new(&mut prof.style.saturation, 0.0..=1.5).text(dim(i18n::tr("饱和"))))
                        .changed();
                    changed |= ui
                        .add(
                            egui::Slider::new(&mut prof.max_fps, 0.5..=rgb::profile::MAX_FPS_LIMIT)
                                .text(dim(i18n::tr("刷新")))
                                .suffix(" fps"),
                        )
                        .on_hover_text(i18n::tr("只影响会动的效果；温度类效果只在颜色变化时才写，稳态零流量"))
                        .changed();
                    changed |= ui
                        .checkbox(&mut prof.keep_on_exit, egui::RichText::new(i18n::tr("退出后保留灯色")).size(11.0))
                        .on_hover_text(i18n::tr("取消 = 退出时把灯交回主板自己的灯效"))
                        .changed();
                });

                for i in 0..prof.segments.len() {
                    let mut identify = false;
                    egui::CollapsingHeader::new(
                        egui::RichText::new(format!("{} · {}", prof.segments[i].name, strategy_kind_label(&prof.segments[i].strategy)))
                            .size(theme::size::MICRO)
                            .color(theme::t().muted)
                            .extra_letter_spacing(theme::track::MICRO),
                    )
                        .id_salt(("rgbseg", i))
                        .default_open(false)
                        .show(ui, |ui| {
                            let seg = &mut prof.segments[i];
                            ui.horizontal(|ui| {
                                changed |= ui
                                    .add(egui::TextEdit::singleline(&mut seg.name).desired_width(130.0))
                                    .changed();
                                let mut kind = strategy_kind(&seg.strategy);
                                let before = kind;
                                egui::ComboBox::from_id_salt(("rgbkind", i))
                                    .selected_text(strategy_kinds()[kind])
                                    .show_ui(ui, |ui| {
                                        for (k, label) in strategy_kinds().iter().enumerate() {
                                            ui.selectable_value(&mut kind, k, *label);
                                        }
                                    });
                                if kind != before {
                                    seg.strategy = strategy_with_kind(&seg.strategy, kind, &default_source);
                                    changed = true;
                                }
                                identify = theme::chip(ui, i18n::tr("识别"), false)
                                    .on_hover_text(i18n::tr("这一路闪白 3 秒——比让风扇满速更安静地确认它对应哪个部件"))
                                    .clicked();
                            });

                            match &mut seg.strategy {
                                Strategy::Off => {}
                                Strategy::Static { color } => {
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("颜色")));
                                        changed |= ui.color_edit_button_srgb(color).changed();
                                    });
                                }
                                Strategy::TempColor { source, cold, warm, t_cold, t_warm } => {
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("温度源")));
                                        changed |= source_combo(ui, i, source, &keys);
                                        ui.label(dim(i18n::tr("凉色")));
                                        changed |= ui.color_edit_button_srgb(cold).changed();
                                        ui.label(dim(i18n::tr("热色")));
                                        changed |= ui.color_edit_button_srgb(warm).changed();
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("区间")));
                                        changed |= ui
                                            .add(egui::DragValue::new(t_cold).range(-20.0..=125.0).suffix("°C"))
                                            .changed();
                                        ui.label(dim("→"));
                                        changed |= ui
                                            .add(egui::DragValue::new(t_warm).range(-20.0..=125.0).suffix("°C"))
                                            .changed();
                                    });
                                }
                                Strategy::TempLevel { source, cold, warm, t_min, t_max } => {
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("温度源")));
                                        changed |= source_combo(ui, i, source, &keys);
                                        ui.label(dim(i18n::tr("底色")));
                                        changed |= ui.color_edit_button_srgb(cold).changed();
                                        ui.label(dim(i18n::tr("水位色")));
                                        changed |= ui.color_edit_button_srgb(warm).changed();
                                    });
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("水位区间")));
                                        changed |= ui
                                            .add(egui::DragValue::new(t_min).range(-20.0..=125.0).suffix("°C"))
                                            .changed();
                                        ui.label(dim("→"));
                                        changed |= ui
                                            .add(egui::DragValue::new(t_max).range(-20.0..=125.0).suffix("°C"))
                                            .changed();
                                        ui.label(dim(i18n::tr("（环形从相位点往上填，条状从起点往后填）")));
                                    });
                                }
                                Strategy::DutyColor { channel, low, high } => {
                                    ui.horizontal(|ui| {
                                        ui.label(dim(i18n::tr("通道")));
                                        let mut ch = *channel as usize;
                                        egui::ComboBox::from_id_salt(("rgbch", i))
                                            .selected_text(i18n::trf("风扇 {}", &[&ch]))
                                            .show_ui(ui, |ui| {
                                                for c in 0..fans {
                                                    if ui.selectable_value(&mut ch, c, i18n::trf("风扇 {}", &[&c])).changed() {
                                                        changed = true;
                                                    }
                                                }
                                            });
                                        *channel = ch as u8;
                                        ui.label(dim(i18n::tr("低占空")));
                                        changed |= ui.color_edit_button_srgb(low).changed();
                                        ui.label(dim(i18n::tr("高占空")));
                                        changed |= ui.color_edit_button_srgb(high).changed();
                                    });
                                }
                                Strategy::Status { standard, gaming, server, quiet, full, alert } => {
                                    ui.horizontal_wrapped(|ui| {
                                        for (label, c) in [
                                            (i18n::tr("标准"), &mut *standard),
                                            (i18n::tr("游戏"), &mut *gaming),
                                            (i18n::tr("服务器"), &mut *server),
                                            (i18n::tr("静音"), &mut *quiet),
                                            (i18n::tr("全速"), &mut *full),
                                            (i18n::tr("告警"), &mut *alert),
                                        ] {
                                            ui.label(dim(label));
                                            changed |= ui.color_edit_button_srgb(c).changed();
                                        }
                                    });
                                }
                            }

ui.horizontal(|ui| {
                                ui.label(dim(i18n::tr("形状")));
                                let mut shape = |ui: &mut egui::Ui, want: Shape, label: &str| {
                                    if theme::chip(ui, label, seg.shape == want).clicked() {
                                        seg.shape = want;
                                        changed = true;
                                    }
                                };
                                shape(ui, Shape::Line, i18n::tr("条状"));
                                shape(ui, Shape::Ring, i18n::tr("环形"));
                                if seg.shape == Shape::Ring {
                                    changed |= ui
                                        .add(egui::DragValue::new(&mut seg.phase).range(0..=1024).prefix(i18n::tr("相位 ")))
                                        .on_hover_text(i18n::tr("硬件灯珠编号里哪一个该当作位置 0(校准:把亮点转到 12 点)"))
                                        .changed();
                                }
                                changed |= ui.checkbox(&mut seg.reversed, theme::micro(i18n::tr("反向"), theme::t().fg_soft)).changed();
                                ui.label(dim(i18n::tr("材质")));
                                for (d, label) in [
                                    (Diffusion::Diffused, i18n::tr("柔光罩")),
                                    (Diffusion::Guide, i18n::tr("导光条")),
                                    (Diffusion::Bare, i18n::tr("裸灯珠")),
                                    (Diffusion::Solid, i18n::tr("整块同色")),
                                ] {
                                    if theme::chip(ui, label, seg.diffusion == d).clicked() {
                                        seg.diffusion = d;
                                        changed = true;
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label(dim(i18n::tr("校准")));
                                changed |= ui
                                    .add(egui::Slider::new(&mut seg.gain, 0.05..=1.0).text(dim(i18n::tr("亮度"))))
                                    .changed();
                                changed |= ui
                                    .add(egui::Slider::new(&mut seg.sat, 0.0..=1.5).text(dim(i18n::tr("饱和"))))
                                    .changed();
                                ui.label(dim(i18n::tr("白点")));
                                for (label, v) in [("R", 0usize), ("G", 1), ("B", 2)] {
                                    ui.label(dim(label));
                                    changed |= ui
                                        .add(
                                            egui::DragValue::new(&mut seg.white[v])
                                                .range(0.5..=1.5)
                                                .speed(0.01)
                                                .fixed_decimals(2),
                                        )
                                        .changed();
                                }
                            });
                            ui.label(dim(i18n::tr("灯珠：起始 / 数量")));
                            ui.horizontal(|ui| {
                                changed |= ui
                                    .add(egui::DragValue::new(&mut seg.first_led).range(0..=1024))
                                    .changed();
                                changed |= ui
                                    .add(egui::DragValue::new(&mut seg.leds).range(1..=128))
                                    .changed();
                            });
                        });
                    if identify {
                        actions.push(RgbAction::Pulse(i));
                    }
                }

if !prof.calibrated {
                    ui.label(
                        egui::RichText::new(
                            i18n::tr(
                                "未校准:灯珠数量 / 形状 / 相位还没实测(用 rgb-tool walk 或识别向导确认)。现在温度类效果会按 128 灯珠铺满整条链。",
                            ),
                        )
                        .size(theme::size::LABEL)
                        .color(warn())
                        .extra_letter_spacing(1.0),
                    );
                }
            });

        if changed {
            prof.calibrated = prof.calibrated || prof.segments.iter().all(|s| s.leds < 128);
            // Apply immediately so the write tick picks it up, but defer the
            // disk write: dragging a slider used to issue tens of atomic saves
            // and log lines per second. The 500 ms debounce fires in update();
            // the dirty flag lets the exit path flush a pending edit too.
            if let Ok(mut g) = self.rgb.lock() {
                if let Some(eng) = g.as_mut() {
                    eng.set_profile(prof);
                }
            }
            self.rgb_profile_dirty.store(true, Ordering::Relaxed);
            self.rgb_save_at = Some(Instant::now() + Duration::from_millis(500));
        }

        for action in actions {
            let mut sentinel_after: Option<bool> = None;
            let msg = {
                let mut g = match self.rgb.lock() {
                    Ok(g) => g,
                    Err(_) => continue,
                };
                let Some(eng) = g.as_mut() else { continue };
                match action {
                    RgbAction::Yielded(true) => {
                        let sentinel = rgb_yield_sentinel_path();
                        match eng.set_yielded(true, &sentinel) {
                            Ok(()) => {
                                sentinel_after = Some(true);
                                Some(i18n::tr("已让给校准,rgb-tool 现在可以用").to_string())
                            }
                            Err(e) => Some(i18n::trf("让给校准失败：{}", &[&e])),
                        }
                    }
                    RgbAction::Yielded(false) => {
                        let sentinel = rgb_yield_sentinel_path();
                        match eng.set_yielded(false, &sentinel) {
                            Ok(()) => {
                                sentinel_after = Some(false);
                                if eng.is_suspended() || eng.is_failed_hard() {
                                    // Cancelling yield is not a resume: never
                                    // re-open the WinUSB handle while the lights
                                    // belong to the board or the breaker tripped.
                                    Some(i18n::tr("已取消让出（挂起中，点「恢复灯效」重新接管）").to_string())
                                } else {
                                    // Take the handle back right now instead of
                                    // waiting for the render tick.
                                    Some(match eng.take_device() {
                                        Ok(()) => i18n::tr("已重新接管灯光控制器").to_string(),
                                        Err(e) => e,
                                    })
                                }
                            }
                            Err(e) => Some(i18n::trf("取消让出失败：{}", &[&e])),
                        }
                    }
                    RgbAction::Release => Some(match eng.release() {
                        Ok(()) => i18n::tr("已把灯交回主板（可点「恢复灯效」重新接管）").to_string(),
                        Err(e) => e,
                    }),
                    RgbAction::Resume => {
                        // A stale calibration sentinel would make the write
                        // tick hand the device straight back; clear it first.
                        let sentinel = rgb_yield_sentinel_path();
                        match eng.set_yielded(false, &sentinel) {
                            Ok(()) => {
                                sentinel_after = Some(false);
                                eng.resume();
                                Some(match eng.take_device() {
                                    Ok(()) => i18n::tr("已恢复灯效并重新接管控制器").to_string(),
                                    Err(e) => i18n::trf("恢复灯效失败：{}", &[&e]),
                                })
                            }
                            Err(e) => {
                                // Do not leave the engine resumed with a stale
                                // sentinel still on disk.
                                eng.set_yielded(true, &sentinel).ok();
                                sentinel_after = Some(true);
                                Some(i18n::trf("恢复灯效失败：{}", &[&e]))
                            }
                        }
                    }
                    RgbAction::Recover => {
                        eng.recover();
                        Some(i18n::tr("已清除连续失败状态，下一拍重试").to_string())
                    }
                    RgbAction::Pulse(i) => {
                        eng.pulse = Some((i, Instant::now() + Duration::from_secs(3)));
                        None
                    }
                }
            };
            if let Some(v) = sentinel_after {
                self.rgb_sentinel_set(v);
            }
            if let Some(m) = msg {
                toast = Some(m);
            }
        }

        if let Some(msg) = toast {
            self.toast = Some((msg, Instant::now()));
        }
    }

    /// The appearance view: zoom, language, reduced motion, power display and
    /// typography. The 10-palette switcher and grain overlay are gone: CORE_DARK
    /// is a global invariant, not a selectable default.
    fn appearance_panel(&mut self, ui: &mut egui::Ui, cfg: &mut AppConfig) {
        let tk = theme::t();
        theme::panel_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            // ---- theme picker: swatch + name, live switch, persisted ----
            theme::section(ui, i18n::tr("主题"), None);
            ui.add_space(theme::space::HALF);
            ui.horizontal_wrapped(|ui| {
                for th in &theme::THEMES {
                    let on = theme::theme_id() == th.id;
                    let resp = ui
                        .allocate_ui_with_layout(
                            egui::vec2(132.0, 26.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                let (sw, _) = ui.allocate_exact_size(
                                    egui::vec2(14.0, 14.0),
                                    egui::Sense::hover(),
                                );
                                let p = ui.painter();
                                p.rect_filled(sw, egui::Rounding::ZERO, th.tokens.bg);
                                p.rect_filled(
                                    egui::Rect::from_min_size(
                                        sw.min + egui::vec2(4.0, 4.0),
                                        egui::vec2(6.0, 6.0),
                                    ),
                                    egui::Rounding::ZERO,
                                    th.tokens.accent,
                                );
                                theme::box_line(p, sw, th.tokens.hair);
                                ui.add_space(4.0);
                                ui.label(theme::label(
                                    i18n::tr(th.name),
                                    if on { tk.fg } else { tk.fg_soft },
                                ));
                            },
                        )
                        .response
                        .interact(egui::Sense::click());
                    if on {
                        theme::box_line(ui.painter(), resp.rect, tk.accent);
                    }
                    if resp.clicked() && !on {
                        theme::set_theme(th.id);
                        cfg.ui_theme = th.id.to_string();
                        theme::install_style(ui.ctx());
                        let msg = i18n::trf("主题已切换：{}", &[&i18n::tr(th.name)]);
                        self.toast = Some((save_toast(cfg, msg), Instant::now()));
                        ui.ctx().request_repaint();
                    }
                }
            });
            ui.label(theme::micro(
                i18n::tr("五套配色，切换立即生效；亮色主题适合白天与高环境光"),
                tk.line_dim,
            ));
            ui.add_space(theme::space::COL);
            theme::section(ui, i18n::tr("界面缩放"), None);
            ui.add_space(theme::space::HALF);
            ui.horizontal(|ui| {
                for z in [1.0, 1.2, 1.4, 1.6, 1.8, 2.0] {
                    let on = (cfg.ui_scale - z).abs() < 0.01;
                    if theme::chip(ui, &format!("{:.0}%", z * 100.0), on).clicked() {
                        cfg.ui_scale = z;
                        apply_ui_scale(ui.ctx(), z);
                    }
                }
            });
            ui.label(theme::micro(
                &i18n::trf(
                    "当前 {}% · 放大所有文字与间距,改完立即生效",
                    &[&format!("{:.0}", cfg.ui_scale * 100.0)],
                ),
                tk.line_dim,
            ));
            ui.add_space(theme::space::COL);
            theme::section(ui, i18n::tr("语言"), None);
            ui.add_space(theme::space::HALF);
            {
                let cur = cfg.language.clone();
                ui.horizontal(|ui| {
                    for (code, label) in [
                        ("", i18n::tr("自动（跟随系统）")),
                        ("zh", i18n::tr("中文")),
                        ("en", "English"),
                    ] {
                        let on = if cur.is_empty() { code.is_empty() } else { cur == code };
                        if theme::chip(ui, label, on).clicked() && !on {
                            cfg.language = code.to_string();
                            i18n::set_language(effective_lang(cfg));
                            let msg = match cfg.save() {
                                Ok(()) => i18n::tr("语言设置已保存").to_string(),
                                Err(e) => i18n::trf("语言设置保存失败：{}", &[&e]),
                            };
                            self.toast = Some((msg, Instant::now()));
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(
                                i18n::tr("fan-tune · 风扇调校").to_string(),
                            ));
                            ui.ctx().request_repaint();
                        }
                    }
                });
            }
            ui.add_space(theme::space::COL);
            theme::section(ui, i18n::tr("动效"), None);
            ui.add_space(theme::space::HALF);
            ui.horizontal(|ui| {
                let reduce = theme::reduce_motion();
                if theme::chip(ui, i18n::tr("减少动效"), reduce)
                    .on_hover_text(i18n::tr("冻结流场与视图淡入(数字照常刷新)"))
                    .clicked()
                {
                    theme::REDUCE_MOTION.store(!reduce, Ordering::Relaxed);
                }
            });
            ui.label(theme::micro(
                i18n::tr("动效只在窗口可见且前台时才跑;托盘/后台时整机降到 1fps"),
                tk.line_dim,
            ));
            ui.add_space(theme::space::COL);
            theme::section(ui, i18n::tr("功耗显示"), None);
            ui.add_space(theme::space::HALF);
            ui.horizontal(|ui| {
                let mut show = cfg.show_power_estimates;
                if ui
                    .checkbox(&mut show, theme::micro(i18n::tr("显示估算功耗"), tk.fg_soft))
                    .on_hover_text(i18n::tr("在左栏显示估算的内存/硬盘/主板/风扇功耗与整机估算；实测 CPU/GPU 始终显示"))
                    .changed()
                {
                    cfg.show_power_estimates = show;
                    self.toast = Some((
                        save_toast(
                            cfg,
                            if show {
                                i18n::tr("已显示估算功耗").to_string()
                            } else {
                                i18n::tr("已隐藏估算功耗").to_string()
                            },
                        ),
                        Instant::now(),
                    ));
                }
            });
            ui.add_space(theme::space::COL);
            theme::section(ui, i18n::tr("排版"), None);
            ui.add_space(theme::space::HALF);
            ui.horizontal(|ui| {
                ui.label(theme::micro(i18n::tr("拉丁/数字"), tk.muted));
                ui.add_space(theme::space::HALF);
                ui.label(theme::label("GEIST MONO · Light/Regular/Medium/SemiBold", tk.fg_soft));
            });
            ui.horizontal(|ui| {
                ui.label(theme::micro(i18n::tr("中文回退"), tk.muted));
                ui.add_space(theme::space::HALF);
                let font_label = match theme::cjk_font_name() {
                    Some(n) => i18n::trf("{}（系统/随程序 fonts/ 字体）", &[&n]),
                    None => i18n::tr("未找到（可把字体放到 exe 旁 fonts/）").to_string(),
                };
                ui.label(theme::label(
                    &font_label,
                    if theme::cjk_font_found() { tk.fg_soft } else { warn() },
                ));
            });
            ui.add_space(theme::space::HALF);
            ui.horizontal(|ui| {
                theme::readout(ui, "MICRO", "11", "pt", tk.fg_soft, 96.0);
                theme::readout(ui, "LABEL", "11.5", "pt", tk.fg_soft, 104.0);
                theme::readout(ui, "BODY", "13.5", "pt", tk.fg_soft, 104.0);
                theme::readout(ui, "NUM", "16.5", "pt", tk.fg_soft, 96.0);
            });
            ui.horizontal(|ui| {
                theme::readout(ui, "TITLE", "16.5", "pt", tk.fg_soft, 96.0);
                theme::readout(ui, "HERO", "72", "pt", tk.fg_soft, 104.0);
            });
        });
    }

    /// The curve plotting board. Split out of `update()` so the centre stage can
    /// show it alone (View::Curve, taller) or alongside the channel rack
    /// (View::Channels). `height` is the plot's min height in points.
    fn curve_editor(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        all_sources: &[String],
        height: f32,
    ) {
        // Drawn as a plotting board: an inset well, hairlines for the
        // grid, square control points, one accent curve.
        let tk = theme::t();
        if cfg.channels.is_empty() {
            // `sanitize` guarantees seven channels, but a racing reload / hand
            // edit must not let this panel index past the end.
            theme::section(ui, i18n::tr("曲线编辑"), None);
            ui.label(theme::micro(i18n::tr("当前配置没有可用通道"), tk.line_dim));
            return;
        }
        let ch = self.selected_fan.min(cfg.channels.len() - 1);
        theme::section(ui, i18n::tr("曲线编辑"), Some(&format!("CH {ch:02}")));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            // channel picker — clicking a card's name also selects,
            // but that alone was not discoverable
            for i in 0..self.nct.fan_count().min(cfg.channels.len()) {
                let name = channel_display_name(&cfg.channels[i]);
                if theme::chip_raw(ui, &name, self.selected_fan == i, tk.fg_soft)
                    .on_hover_text(i18n::tr("点这里切换要编辑的通道"))
                    .clicked()
                {
                    self.selected_fan = i;
                }
            }
        });
        let c = &mut cfg.channels[ch];
        ui.horizontal(|ui| {
            ui.label(theme::micro(i18n::tr("温度源"), tk.muted));
            egui::ComboBox::from_id_salt("src")
                .selected_text(&c.source)
                .width(180.0)
                .show_ui(ui, |ui| {
                    for s in all_sources {
                        if s != &c.source {
                            ui.selectable_value(&mut c.source, s.clone(), s);
                        }
                    }
                });
            ui.label(theme::micro(i18n::tr("双击添加 · 拖动调整 · 右键删除"), tk.line_dim));
        });

        let (resp, painter) = ui.allocate_painter(
            egui::vec2(ui.available_width(), height),
            egui::Sense::click_and_drag(),
        );
        let rect = resp.rect;
        let (tmin, tmax) = (CURVE_T_MIN, CURVE_T_MAX);
        let (dmin, dmax) = (CURVE_D_MIN, CURVE_D_MAX);
        let tx = |t: f32| rect.left() + (t - tmin) / (tmax - tmin) * rect.width();
        let ty = |d: f32| rect.bottom() - (d - dmin) / (dmax - dmin) * rect.height();

        painter.rect_filled(rect, egui::Rounding::ZERO, tk.well);
        theme::box_line(&painter, rect, tk.hair);
        // corner crop marks, faint: the board is a registration frame
        theme::corner_marks(&painter, rect, 5.0, tk.line_faint);
        let tick_font = theme::Weight::Regular.font(theme::size::MICRO);
        for t in (20..=90).step_by(10) {
            let x = tx(t as f32);
            theme::vline(&painter, x, egui::Rangef::new(rect.top(), rect.bottom()), tk.line_faint);
            painter.text(
                egui::pos2(x, rect.bottom() - 4.0),
                egui::Align2::CENTER_BOTTOM,
                format!("{t}°"),
                tick_font.clone(),
                tk.mark,
            );
        }
        for d in (0..=100).step_by(25) {
            let y = ty(d as f32);
            theme::hline(&painter, egui::Rangef::new(rect.left(), rect.right()), y, tk.line_faint);
            painter.text(
                egui::pos2(rect.left() + 4.0, y - 2.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{d}%"),
                tick_font.clone(),
                tk.mark,
            );
        }

        // Current working point: dashed crosshair + 4 px intersection + live
        // 14 pt readout (eval_curve on the real source, not a fake number).
        let cur = self.resolve_channel(&cfg.channels[ch]);
        let work_duty = cur.map(|t| eval_curve(&cfg.channels[ch].points, t));
        let pts = cfg.channels[ch].points.clone();
        if let (Some(t), Some(d)) = (cur, work_duty) {
            let wx = tx(t.clamp(tmin, tmax));
            let wy = ty(d.clamp(dmin, dmax));
            let cross = egui::Stroke::new(1.0_f32, tk.line_dim);
            painter.add(egui::Shape::dashed_line(
                &[egui::pos2(wx, rect.top()), egui::pos2(wx, rect.bottom())],
                cross, 4.0, 4.0,
            ));
            painter.add(egui::Shape::dashed_line(
                &[egui::pos2(rect.left(), wy), egui::pos2(rect.right(), wy)],
                cross, 4.0, 4.0,
            ));
            painter.rect_filled(
                egui::Rect::from_center_size(egui::pos2(wx, wy), egui::Vec2::splat(4.0)),
                egui::Rounding::ZERO, tk.silver,
            );
            let lx = if wx + 120.0 > rect.right() { wx - 8.0 } else { wx + 8.0 };
            let align = if wx + 120.0 > rect.right() { egui::Align2::RIGHT_TOP } else { egui::Align2::LEFT_TOP };
            painter.text(
                egui::pos2(lx, rect.top() + 6.0),
                align,
                format!("{d:.0}% @ {t:.1}°C"),
                theme::Weight::Medium.font(14.0),
                tk.silver,
            );
        }

        // filled area under curve (silver-blue, no orange inflation)
        if pts.len() >= 2 {
            let mut poly: Vec<egui::Pos2> = pts
                .iter()
                .map(|p| egui::pos2(tx(p[0].clamp(tmin, tmax)), ty(p[1].clamp(dmin, dmax))))
                .collect();
            poly.insert(0, egui::pos2(poly[0].x, rect.bottom()));
            poly.push(egui::pos2(poly[poly.len() - 1].x, rect.bottom()));
            painter.add(egui::Shape::convex_polygon(
                poly,
                accent().gamma_multiply(0.10),
                egui::Stroke::NONE,
            ));
            let lines: Vec<egui::Pos2> = pts
                .iter()
                .map(|p| egui::pos2(tx(p[0].clamp(tmin, tmax)), ty(p[1].clamp(dmin, dmax))))
                .collect();
            painter.add(egui::Shape::line(lines, egui::Stroke::new(1.8_f32, silver())));
        }
        // control points — hover or drag shows the exact (duty @ temp)
        // values; the active point goes accent. Squares, not dots:
        // every corner in this language is square.
        let ptr = resp.interact_pointer_pos();
        let mut delete_idx: Option<usize> = None;
        let dragging_pt = if resp.dragged() { self.curve_edit } else { None };
        for (pi, p) in pts.iter().enumerate() {
            let cpos = curve_point_px(*p, rect);
            let near = ptr.map_or(false, |ip| ip.distance(cpos) <= CURVE_HIT_RADIUS);
            let is_drag = matches!(dragging_pt, Some((ech, epi)) if ech == ch && epi == pi);
            let hot = near || is_drag;
            let side = if hot { 8.0 } else { 6.0 };
            let pr = egui::Rect::from_center_size(cpos, egui::Vec2::splat(side));
            let fill = if hot { tk.silver } else { accent() };
            painter.rect_filled(pr, egui::Rounding::ZERO, fill);
            theme::box_line(&painter, pr, tk.bg);
            if hot {
                // flip the readout below the point near the top edge
                let (lpos, align) = if cpos.y - 16.0 < rect.top() {
                    (cpos + egui::vec2(0.0, 13.0), egui::Align2::CENTER_TOP)
                } else {
                    (cpos + egui::vec2(0.0, -13.0), egui::Align2::CENTER_BOTTOM)
                };
                painter.text(
                    lpos,
                    align,
                    format!("{:.0}% @ {:.0}°C", p[1], p[0]),
                    theme::Weight::Medium.font(theme::size::LABEL),
                    tk.fg,
                );
            }
            if resp.secondary_clicked() && near && pts.len() > 2 {
                delete_idx = Some(pi);
            }
        }
        // C1: choose the drag target once, on the frame the drag starts. The
        // old code re-scanned "near a point" every frame while dragging, so
        // dragging past another point hijacked the drag — and a stale target
        // was never cleared on release, teleporting on the next drag.
        if resp.drag_started() {
            self.curve_edit = ptr
                .and_then(|ip| pick_drag_point(&pts, ip, rect, CURVE_HIT_RADIUS))
                .map(|pi| (ch, pi));
        }
        if let Some(pi) = delete_idx {
            let len = cfg.channels[ch].points.len();
            if pi < len && len > 2 {
                cfg.channels[ch].points.remove(pi);
                // Deleting the edited point — or one before it, which shifts
                // its index — invalidates the drag target.
                self.curve_edit = curve_edit_after_delete(self.curve_edit, ch, pi);
            }
        }
        if resp.dragged() {
            if let Some((ech, epi)) = self.curve_edit {
                if ech == ch {
                    if let Some(ip) = ptr {
                        if epi < cfg.channels[ch].points.len() {
                            let [t, d] = curve_value_from_pointer(ip, rect);
                            let p = &mut cfg.channels[ch].points;
                            p[epi] = [t, d];
                            p.sort_by(|a, b| a[0].total_cmp(&b[0]));
                            if let Some(newi) = p.iter().position(|q| q[0] == t) {
                                self.curve_edit = Some((ch, newi));
                            }
                        } else {
                            self.curve_edit = None;
                        }
                    }
                    self.apply_channel(ch, cfg);
                }
            }
        } else if !resp.drag_started() {
            // Release (or a plain click) ends the drag. Clearing here is what
            // keeps the next press-on-empty-space from moving an old point.
            self.curve_edit = None;
        }
        if resp.double_clicked() {
            if let Some(ip) = ptr {
                let [t, d] = curve_value_from_pointer(ip, rect);
                cfg.channels[ch].points.push([t, d]);
                cfg.channels[ch]
                    .points
                    .sort_by(|a, b| a[0].total_cmp(&b[0]));
            }
        }
    }

    fn restore_channel_auto(&mut self, i: usize, cfg: &mut AppConfig) {
        // Bounded here as well as at the call site: this writes the config, and
        // a channel index from elsewhere (a future hotkey, a saved selection)
        // must not index past the config's end.
        if i >= cfg.channels.len() || i >= self.nct.fan_count() {
            return;
        }
        let ok = self.nct.restore_auto(i);
        cfg.channels[i].mode = FanMode::Auto;
        let name = channel_display_name(&cfg.channels[i]);
        self.toast = Some((
            if ok {
                i18n::trf("{} 已恢复 BIOS 自动", &[&name])
            } else {
                i18n::trf("{} 本会话未接管过", &[&name])
            },
            Instant::now(),
        ));
    }

    /// The operable THERMAL CORE stage: core cabin + inspector + channel band
    /// + action row. All responsive arithmetic is derived from the live stage
    /// rect; no hardcoded 520/348/209/440/168 sizes.
    #[allow(clippy::too_many_arguments)]
    /// Size the panel to the monitor's work area, a few frames after start.
    ///
    /// The viewport builder's `with_maximized` does not stick on this machine:
    /// Windows reports the window as maximized while it only covers 81 % of the
    /// work area (an explicit inner size won over the maximize request), which
    /// at a 2.1x zoom left a 983x560-point canvas and read as "the UI is too
    /// small". Placing the panel explicitly — outer frame at the work area's
    /// corner, client area sized to the work area minus the frame — is the only
    /// reliable way to fill the screen here.
    ///
    /// Retried for a handful of frames because the earliest ones run before the
    /// window manager has settled, and re-armed while the panel is hidden in
    /// the tray so raising it from the tray fits it again.
    fn fit_window(&mut self, ctx: &egui::Context) {
        /// How close to the work area counts as "filled".
        const TOLERANCE: f32 = 0.96;
        /// Give up after this many frames: past that the user has the window.
        const MAX_TRIES: u32 = 8;

        if self.hidden.load(Ordering::Relaxed) {
            // Hidden in the tray: fit again when the panel is raised.
            self.fit_tries = 0;
            return;
        }
        if self.fit_tries >= MAX_TRIES {
            return;
        }
        let ppp = ctx.pixels_per_point();
        if ppp <= 0.0 {
            return;
        }
        let Some((work, frame_h)) = panel_work_area() else {
            self.fit_tries = MAX_TRIES;
            return;
        };
        let have = ctx.screen_rect().size() * ppp;
        let want = egui::vec2(work.width(), work.height() - frame_h);
        if have.x >= want.x * TOLERANCE && have.y >= want.y * TOLERANCE {
            self.fit_tries = MAX_TRIES;
            glog(&format!(
                "fit: filled — client {:.0}x{:.0} px, work area {:.0}x{:.0} px",
                have.x,
                have.y,
                work.width(),
                work.height()
            ));
            return;
        }
        self.fit_tries += 1;
        // A maximized window ignores position/size, so drop the state first.
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(work.min / ppp));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(want / ppp));
        ctx.request_repaint();
        glog(&format!(
            "fit: try {} — client {:.0}x{:.0} -> {:.0}x{:.0} px (frame {frame_h:.0}, ppp {ppp:.3})",
            self.fit_tries,
            have.x,
            have.y,
            want.x,
            want.y
        ));
    }

    fn channels_stage(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        cfg: &mut AppConfig,
        reading: &NctReading,
        snap: &TelemetrySnapshot,
        targets: &[Option<f32>; 7],
        all_sources: &[String],
        core_temps: &[(String, f32)],
        failing: &[bool; 7],
        safe_channels: &[bool; 7],
        write_failing: &[bool; 7],
        capability: Option<&[CapabilityRow]>,
        sel: usize,
        shown: usize,
        animating: bool,
        wgpu_active: bool,
        health_dot: &egui::Color32,
        exp_tip: &str,
        quick_save: &mut bool,
        ovr: &mut FanOverride,
    ) {
        let tk = theme::t();
        // Measure the space this stage ACTUALLY has. Deriving it from
        // ctx.screen_rect() over-counted by the rail + panel margins, so on a
        // maximized window the band was wider than the central panel: the
        // inspector fell outside the clip rect and the right half went black.
        let avail_w = ui.available_width().max(320.0);
        let avail_h = ui.available_height().max(360.0);

        let stage_w = avail_w;
        let stage_h = avail_h;
        // 44 = channel band, 36 = action row, 12/32 = gaps.
        let upper_h = (stage_h - 44.0 - 36.0 - 12.0 - 32.0).max(260.0);
        let narrow = stage_w < 700.0;
        let core_w = if narrow { stage_w } else { (stage_w * 0.66).min(stage_w - 240.0) };
        let insp_w = if narrow { stage_w } else { (stage_w - core_w - 16.0).max(200.0) };
        let core_h = if narrow { upper_h * 0.62 } else { upper_h };
        let insp_h = if narrow { (upper_h - core_h - 12.0).max(160.0) } else { upper_h };

        let rpm = reading.fans_rpm.get(sel).copied().flatten();
        let duty = reading.controls_pct.get(sel).copied().flatten();
        let target = targets.get(sel).copied().flatten();
        let c = &cfg.channels[sel];
        let mode_prev = c.mode;
        let enabled = c.enabled;

        let src_temp = self.resolve_channel(c);
        let curve_duty = src_temp.map(|t| eval_curve(&c.points, t));
        let commanded_duty = match c.mode {
            FanMode::Manual => c.manual_duty,
            FanMode::Budget => duty.or(target).unwrap_or(0.0),
            FanMode::Curve => curve_duty.unwrap_or(0.0),
            FanMode::Auto => duty.unwrap_or(0.0),
        };
        let actual_duty = duty.unwrap_or(0.0);
        // Thermal load arc from the real temperature source (20..95°C → 0..1).
        let heat = src_temp.map(|t| ((t - 20.0) / 75.0).clamp(0.0, 1.0)).unwrap_or(0.0);
        let mut warn_level = match src_temp {
            Some(t) if t >= 78.0 => 1.0,
            None => 0.6,
            _ => 0.0,
        };
        if safe_channels.get(sel).copied().unwrap_or(false)
            || write_failing.get(sel).copied().unwrap_or(false)
        {
            warn_level = 1.0;
        }

        // High-frequency impulse: injected on commanded duty or real RPM
        // change, decayed with stable_dt. No animation while hidden/unfocused.
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        if animating && !theme::reduce_motion() {
            self.core_time += dt;
            let d_cmd = (commanded_duty - self.core_last_cmd).abs();
            let d_rpm = rpm.unwrap_or(0.0) - self.core_last_rpm;
            if d_cmd > 0.05 || d_rpm.abs() > 1.0 {
                self.core_impulse =
                    (self.core_impulse + d_cmd * 0.02 + d_rpm.abs() / 400.0).min(1.0);
            }
            self.core_impulse *= (-dt / 0.45).exp();
            // Same-frame response while dragging: the lag sector carries the
            // hardware latency, the hero must not add a second visual lag (G9).
            self.core_display_duty = commanded_duty;
        } else {
            self.core_impulse = 0.0;
            self.core_display_duty = commanded_duty;
        }
        self.core_last_cmd = commanded_duty;
        self.core_last_rpm = rpm.unwrap_or(0.0);

        let hero_size = if core_w <= 420.0 {
            theme::size::HERO_SMALL
        } else {
            theme::size::HERO
        };
        let hero_text = match c.mode {
            FanMode::Budget => format!("{:.0}°", c.budget_c),
            _ => format!("{:.0}%", self.core_display_duty),
        };
        let sub_text = if duty.is_none() && rpm.is_none() {
            i18n::tr("BIOS 托管 / 无读数").to_string()
        } else {
            let rpm_s = rpm.map(|r| format!("{r:.0}")).unwrap_or_else(|| "—".into());
            let dt_s = match src_temp {
                Some(t) => format!("{t:.1}°C"),
                None => "—".into(),
            };
            i18n::trf(
                "实际 {}% · {} rpm · {}",
                &[&format!("{actual_duty:.0}"), &rpm_s, &dt_s],
            )
        };
        let pulse_active = self
            .pulse
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(false, |(ch, until)| ch == sel && Instant::now() < until);
        let read_only = !enabled || c.mode == FanMode::Auto;
        let curve_hint = c.mode == FanMode::Curve;

        // --- Core cabin (#12161B, top highlight, 1 px hairline) ---
        // Reserve the whole upper band ONCE, then split it explicitly into
        // core | inspector. Allocating them separately on the vertical `ui`
        // stacked them one above the other (core row 1, inspector row 2
        // pushed off-screen, right half empty) — the exact bug visible on a
        // maximized window.
        let (band_rect, _) = ui.allocate_exact_size(
            egui::vec2(stage_w, upper_h),
            egui::Sense::hover(),
        );
        let core_rect = egui::Rect::from_min_size(
            band_rect.min,
            egui::vec2(core_w, core_h),
        );
        let insp_rect = if narrow {
            egui::Rect::from_min_size(
                egui::pos2(band_rect.left(), core_rect.bottom() + 12.0),
                egui::vec2(insp_w, insp_h),
            )
        } else {
            egui::Rect::from_min_size(
                egui::pos2(band_rect.left() + core_w + 16.0, band_rect.top()),
                egui::vec2(insp_w, insp_h),
            )
        };
        // Paint the cabin background BEFORE allocating the gauge painter:
        // `ui.painter()` draws on top of earlier child painters, so a later
        // rect_filled(core_rect) would completely bury the THERMAL CORE gauge.
        {
            let cp = ui.painter();
            cp.rect_filled(core_rect, egui::Rounding::ZERO, tk.case);
            theme::box_line(cp, core_rect, tk.hair);
        }
        let gauge_rect = core_rect.shrink(24.0);
        // Paint and interact on the cabin rect directly, with a clip rect
        // pinned to it. Child-Ui allocation made the gauge's origin depend on
        // the parent's cursor (the painter landed a few hundred pixels right
        // of the cabin, so the circle was drawn past the window edge). An
        // explicit rect + clipped painter cannot drift: the gauge is centred on
        // the cabin by construction.
        let grect = gauge_rect;
        let painter = ui.painter().with_clip_rect(gauge_rect);
        let resp = ui.allocate_rect(gauge_rect, egui::Sense::click_and_drag());
        let center = grect.center();
        {
            theme::hline(
                &painter,
                egui::Rangef::new(core_rect.left(), core_rect.right()),
                core_rect.top(),
                tk.highlight,
            );
        }
        painter.text(
            egui::pos2(core_rect.left() + 16.0, core_rect.top() + 12.0),
            egui::Align2::LEFT_TOP,
            i18n::tr("THERMAL CORE"),
            theme::Weight::Medium.font(theme::size::MICRO),
            tk.muted,
        );
        painter.text(
            egui::pos2(core_rect.right() - 16.0, core_rect.top() + 12.0),
            egui::Align2::RIGHT_TOP,
            &channel_display_name(c),
            theme::Weight::Medium.font(theme::size::MICRO),
            tk.fg_soft,
        );

        // Budget mode maps the arc 0..100 to 40..95 °C; keep hero, drag handle
        // and arc in the same coordinate space (G7).
        let core_duty = if c.mode == FanMode::Budget {
            ((c.budget_c - 40.0) / 0.55).clamp(0.0, 100.0)
        } else {
            self.core_display_duty
        };
        let u = thermal_core::CoreUniforms {
            duty: core_duty,
            heat,
            rpm: rpm.unwrap_or(0.0),
            // Single meaning on every path: actual measured duty (0..100),
            // so the command-vs-measured lag sector always reflects reality (G1).
            impulse: actual_duty,
            time: self.core_time,
            warn_level,
            reduced_motion: if theme::reduce_motion() { 1.0 } else { 0.0 },
            active: if enabled { 1.0 } else { 0.35 },
        };
        thermal_core::paint_core(
            &painter,
            grect,
            wgpu_active,
            &u,
            &hero_text,
            hero_size,
            &sub_text,
            &reading.controls_pct,
            pulse_active,
            curve_hint,
            read_only,
        );

        // Direct manipulation: pointer angle → 270° arc. Keyboard +/- and
        // arrows provide an equivalent control.
        let mut core_cmd: Option<f32> = None;
        let editable = enabled && matches!(c.mode, FanMode::Manual | FanMode::Budget);
        if editable {
            if let Some(ptr) = resp.interact_pointer_pos() {
                if resp.dragged() || resp.clicked() {
                    core_cmd = Some(thermal_core::pointer_to_frac(center, ptr) * 100.0);
                }
            }
            let step = ctx.input(|i| {
                let mut s = 0.0f32;
                for k in [
                    egui::Key::ArrowUp,
                    egui::Key::ArrowRight,
                    egui::Key::Equals,
                    egui::Key::Plus,
                ] {
                    if i.key_pressed(k) {
                        s += 2.0;
                    }
                }
                for k in [egui::Key::ArrowDown, egui::Key::ArrowLeft, egui::Key::Minus] {
                    if i.key_pressed(k) {
                        s -= 2.0;
                    }
                }
                s
            });
            if step != 0.0 {
                core_cmd = Some((commanded_duty + step).clamp(0.0, 100.0));
            }
        } else if curve_hint && resp.clicked() {
            self.toast = Some((i18n::tr("打开曲线编辑器").to_string(), Instant::now()));
        } else if resp.clicked() && read_only {
            self.toast = Some((i18n::tr("BIOS 托管 / 无读数").to_string(), Instant::now()));
        }

        // --- Inspector (#171B21), scrollable so 960×640 never overflows ---
        let mut insp_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(insp_rect.shrink(12.0)));
        let ip = insp_ui.painter();
        ip.rect_filled(insp_rect, egui::Rounding::ZERO, tk.case_hi);
        theme::box_line(ip, insp_rect, tk.hair);
        let mut inspector_apply = false;
        let mut inspector_mode_changed = false;
        let mut open_curve = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(&mut insp_ui, |ui| {
                let c = &mut cfg.channels[sel];
                ui.label(theme::tracked(
                    &channel_display_name(c),
                    theme::size::NUM,
                    theme::Weight::SemiBold,
                    text(),
                    theme::track::TITLE,
                ));
                ui.add_space(theme::space::UNIT);
                let toggle_label = if c.enabled {
                    i18n::tr("已交给本程序")
                } else {
                    i18n::tr("交给本程序")
                };
                if theme::action_button(ui, toggle_label, c.enabled, 32.0).clicked() {
                    c.enabled = !c.enabled;
                    *quick_save = true;
                    inspector_apply = true;
                }
                ui.add_space(theme::space::UNIT);
                ui.label(theme::micro(i18n::tr("控制方式"), tk.muted));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                    let mut pick = |ui: &mut egui::Ui, want: FanMode, label: &str| {
                        if theme::chip(ui, label, c.mode == want).clicked() {
                            c.mode = want;
                            *quick_save = true;
                        }
                    };
                    pick(ui, FanMode::Auto, i18n::tr("自动"));
                    pick(ui, FanMode::Manual, i18n::tr("手动"));
                    pick(ui, FanMode::Curve, i18n::tr("曲线"));
                    pick(ui, FanMode::Budget, i18n::tr("预算"));
                });
                ui.add_space(theme::space::UNIT);
                match c.mode {
                    FanMode::Manual if c.enabled => {
                        ui.horizontal(|ui| {
                            ui.label(theme::label(i18n::tr("固定占空"), tk.fg_soft));
                            let r = ui.add(
                                egui::Slider::new(&mut c.manual_duty, 0.0..=100.0).suffix(" %"),
                            );
                            if r.dragged() {
                                inspector_apply = true;
                            }
                        });
                    }
                    FanMode::Budget if c.enabled => {
                        ui.horizontal(|ui| {
                            ui.label(theme::label(i18n::tr("温度上限"), tk.fg_soft));
                            let r = ui.add(
                                egui::Slider::new(&mut c.budget_c, 40.0..=95.0).suffix(" °C"),
                            );
                            if r.dragged() {
                                inspector_apply = true;
                            }
                        });
                    }
                    FanMode::Curve if c.enabled => {
                        if theme::chip(ui, i18n::tr("打开曲线编辑器"), false).clicked() {
                            open_curve = true;
                        }
                    }
                    _ => {}
                }
                if mode_prev != c.mode {
                    inspector_mode_changed = c.mode == FanMode::Auto;
                    inspector_apply = true;
                }
                ui.add_space(theme::space::UNIT);
                ui.label(theme::micro(i18n::tr("温度来源"), tk.muted));
                let real_keys: Vec<String> = all_sources
                    .iter()
                    .filter(|k| {
                        !(k.contains("PECI")
                            && !reading.temps.iter().any(|(n, _)| n.contains("PECI")))
                    })
                    .cloned()
                    .collect();
                let mut single = c.source.clone();
                if single.contains("PECI")
                    && !reading.temps.iter().any(|(n, _)| n.contains("PECI"))
                    && !core_temps.is_empty()
                {
                    single = "cpu:0".to_string();
                    c.source = single.clone();
                    *quick_save = true;
                }
                if source_combo(ui, sel, &mut single, &real_keys) {
                    c.source = single;
                    c.sources.clear();
                    *quick_save = true;
                }
                ui.add_space(theme::space::UNIT);
                // Collapsible detailed settings — every knob preserved.
                let mut detail_open = self.detail_open;
                let detail = egui::CollapsingHeader::new(theme::micro(
                    if detail_open {
                        i18n::tr("收起详细设置")
                    } else {
                        i18n::tr("详细设置")
                    },
                    tk.muted,
                ))
                .id_salt("detail-settings")
                .default_open(detail_open)
                .show(ui, |ui| {
                    // Header click toggles the header's own expanded state;
                    // track it via CollapsingHeader's response below instead.
                    ui.horizontal(|ui| {
                        if ui
                            .checkbox(&mut c.enabled, theme::label(i18n::tr("交给本程序"), tk.fg))
                            .changed()
                        {
                            *quick_save = true;
                        }
                        if ui
                            .checkbox(&mut c.protected, theme::label(i18n::tr("保护"), tk.fg_soft))
                            .changed()
                        {
                            *quick_save = true;
                        }
                    });
                    if !c.sources.is_empty() {
                        ui.label(theme::micro(i18n::tr("多源合成"), tk.muted));
                        ui.horizontal_wrapped(|ui| {
                            for key in &real_keys {
                                let on = c.sources.iter().any(|k| k == key);
                                if theme::chip_raw(ui, key, on, tk.fg_soft).clicked() {
                                    if on {
                                        c.sources.retain(|k| k != key);
                                    } else {
                                        c.sources.push(key.clone());
                                    }
                                    *quick_save = true;
                                }
                            }
                        });
                        let mut pick = |ui: &mut egui::Ui, want: SourceCombine, label: &str| {
                            if theme::chip(ui, label, c.combine == want).clicked() {
                                c.combine = want;
                                *quick_save = true;
                            }
                        };
                        ui.horizontal(|ui| {
                            pick(ui, SourceCombine::Max, i18n::tr("取最大"));
                            pick(ui, SourceCombine::Avg, i18n::tr("取平均"));
                        });
                    }
                    ui.add_space(theme::space::HALF);
                    ui.label(theme::micro(i18n::tr("响应调优"), tk.muted));
                    let mut field = |ui: &mut egui::Ui,
                                     label: &str,
                                     value: &mut f32,
                                     max: f32,
                                     suffix: &str,
                                     decimals: usize| {
                        ui.horizontal(|ui| {
                            ui.label(theme::label(label, tk.fg_soft));
                            let (_, resp) = theme::number_field(
                                ui, value, 0.0..=max, suffix, decimals, 88.0,
                            );
                            if resp.changed() {
                                *quick_save = true;
                            }
                        });
                    };
                    field(ui, i18n::tr("迟滞"), &mut c.hysteresis_c, 10.0, " °C", 1);
                    field(ui, i18n::tr("升速上限"), &mut c.ramp_up_pct_s, 200.0, " %/s", 0);
                    field(ui, i18n::tr("降速上限"), &mut c.ramp_down_pct_s, 200.0, " %/s", 0);
                    let mut smooth = ((1.0 - c.ema_alpha.clamp(0.1, 1.0)) * 100.0).round();
                    ui.horizontal(|ui| {
                        ui.label(theme::label(i18n::tr("平滑"), tk.fg_soft));
                        let (_, resp) =
                            theme::number_field(ui, &mut smooth, 0.0..=90.0, " %", 0, 88.0);
                        if resp.changed() {
                            c.ema_alpha = 1.0 - smooth / 100.0;
                            *quick_save = true;
                        }
                    });
                    if ui
                        .checkbox(
                            &mut c.spin_up,
                            theme::label(i18n::tr("启动助推（从静止短暂全速）"), tk.fg_soft),
                        )
                        .changed()
                    {
                        *quick_save = true;
                    }
                });
                if detail.header_response.clicked() {
                    detail_open = !detail_open;
                }
                self.detail_open = detail_open;

                // --- Live trace: what this channel was asked to do vs. what it
                // actually did over the last ~96 s, plus the three numbers that
                // matter right now. Fills the inspector's lower half with data
                // instead of empty panel.
                ui.add_space(theme::space::UNIT);
                ui.label(theme::micro(i18n::tr("实时"), tk.muted));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(18.0, 2.0);
                    let rpm_s = rpm.map(|r| format!("{r:.0}")).unwrap_or_else(|| "—".into());
                    let mut stat = |ui: &mut egui::Ui, name: &str, value: String, color| {
                        ui.vertical(|ui| {
                            ui.label(theme::micro(name, tk.muted));
                            ui.label(theme::num(
                                &value,
                                theme::size::NUM,
                                theme::Weight::SemiBold,
                                color,
                            ));
                        });
                    };
                    stat(ui, i18n::tr("指令"), format!("{commanded_duty:.0}%"), tk.fg);
                    stat(ui, i18n::tr("实测"), format!("{actual_duty:.0}%"), tk.silver);
                    stat(ui, i18n::tr("转速"), rpm_s, tk.fg);
                });
                let hist: Vec<f32> = self
                    .duty_hist
                    .get(sel)
                    .map(|h| h.iter().copied().collect())
                    .unwrap_or_default();
                let (trace_rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 96.0),
                    egui::Sense::hover(),
                );
                let tp = ui.painter().with_clip_rect(trace_rect);
                tp.rect_filled(trace_rect, egui::Rounding::ZERO, tk.case);
                theme::box_line(&tp, trace_rect, tk.hair);
                theme::hline(
                    &tp,
                    egui::Rangef::new(trace_rect.left() + 8.0, trace_rect.right() - 8.0),
                    trace_rect.bottom() - 8.0,
                    tk.line_dim,
                );
                theme::spark(
                    &tp,
                    trace_rect.shrink2(egui::vec2(8.0, 10.0)),
                    &hist,
                    0.0,
                    100.0,
                    tk.silver,
                );
                ui.label(theme::micro(i18n::tr("占空历史 · 约 96 秒"), tk.muted));

                if safe_channels.get(sel).copied().unwrap_or(false)
                    || failing.get(sel).copied().unwrap_or(false)
                    || write_failing.get(sel).copied().unwrap_or(false)
                {
                    ui.add_space(theme::space::HALF);
                    if safe_channels.get(sel).copied().unwrap_or(false) {
                        theme::status_badge(
                            ui,
                            &i18n::trf("温度源失效 · 安全占空 {}%", &[&format!("{SAFE_DUTY:.0}")]),
                            warn(),
                        );
                    } else if failing.get(sel).copied().unwrap_or(false) {
                        theme::status_badge(ui, i18n::tr("温度源异常"), warn());
                    }
                    if write_failing.get(sel).copied().unwrap_or(false) {
                        theme::status_badge(ui, i18n::tr("写入失败"), hot());
                    }
                }
            });

        if let Some(v) = core_cmd {
            match cfg.channels[sel].mode {
                FanMode::Manual => {
                    cfg.channels[sel].manual_duty = v.clamp(0.0, 100.0);
                    self.apply_channel(sel, cfg);
                    *quick_save = true;
                }
                FanMode::Budget => {
                    cfg.channels[sel].budget_c = 40.0 + v.clamp(0.0, 100.0) * 0.55;
                    *quick_save = true;
                }
                _ => {}
            }
        }
        if open_curve {
            self.switch_view(View::Curve, animating);
        }
        if inspector_mode_changed {
            self.restore_channel_auto(sel, cfg);
        } else if inspector_apply {
            self.apply_channel(sel, cfg);
        }

        // --- Channel switch band: 44 px single row, up to 4 segments ---
        ui.add_space(12.0);
        let (band_rect, _) = ui.allocate_exact_size(egui::vec2(stage_w, 44.0), egui::Sense::hover());
        let seg_n = shown.min(4).max(1);
        let seg_w = band_rect.width() / seg_n as f32;
        let mut picked: Option<usize> = None;
        let band_p = ui.painter();
        band_p.rect_filled(band_rect, egui::Rounding::ZERO, tk.case);
        theme::box_line(band_p, band_rect, tk.hair);
        for i in 0..seg_n {
            let r = egui::Rect::from_min_size(
                egui::pos2(band_rect.left() + i as f32 * seg_w, band_rect.top()),
                egui::vec2(seg_w, 44.0),
            );
            let seg_rect = r.shrink2(egui::vec2(4.0, 2.0));
            let resp = ui.allocate_rect(seg_rect, egui::Sense::click());
            let active = i == sel;
            let p = ui.painter();
            let fill = if active {
                egui::Color32::from_rgb(0x1B, 0x20, 0x27)
            } else if resp.hovered() {
                tk.panel_hi
            } else {
                tk.case
            };
            p.rect_filled(seg_rect, egui::Rounding::ZERO, fill);
            theme::box_line(p, seg_rect, if active { tk.accent } else { tk.hair });
            if active {
                p.circle_filled(
                    egui::pos2(seg_rect.left() + 8.0, seg_rect.center().y),
                    3.0_f32,
                    tk.silver,
                );
            }
            let rpm_s = reading
                .fans_rpm
                .get(i)
                .copied()
                .flatten()
                .map(|v| format!("{v:.0}"))
                .unwrap_or_else(|| "—".into());
            let pct_s = reading
                .controls_pct
                .get(i)
                .copied()
                .flatten()
                .map(|v| format!("{v:.0}%"))
                .unwrap_or_else(|| "—".into());
            let txt = i18n::trf("通道 {} · {} · {}", &[&format!("{i:02}"), &rpm_s, &pct_s]);
            let job = theme::tracked(
                &txt,
                theme::size::MICRO,
                if active { theme::Weight::SemiBold } else { theme::Weight::Medium },
                if active { tk.silver } else { tk.muted },
                0.2,
            );
            let galley = ui.fonts(|f| f.layout_job(job));
            p.galley(
                egui::pos2(seg_rect.left() + 18.0, seg_rect.top() + 8.0),
                galley,
                if active { tk.silver } else { tk.muted },
            );
            let duty_pct = reading.controls_pct.get(i).copied().flatten().unwrap_or(0.0);
            let bar = egui::Rect::from_min_size(
                egui::pos2(seg_rect.left() + 2.0, seg_rect.bottom() - 5.0),
                egui::vec2(
                    (seg_rect.width() - 4.0) * (duty_pct / 100.0).clamp(0.0, 1.0),
                    2.0,
                ),
            );
            p.rect_filled(bar, egui::Rounding::ZERO, if active { tk.silver } else { tk.accent });
            if resp.clicked() && i != sel {
                picked = Some(i);
            }
        }
        if let Some(i) = picked {
            self.selected_fan = i;
        }

        // --- Bottom action row: 36 px ---
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.set_height(36.0);
            if theme::action_button(ui, i18n::tr("保存配置"), true, 28.0).clicked() {
                let msg = save_toast(cfg, i18n::tr("配置已保存").into());
                self.toast = Some((msg, Instant::now()));
            }
            if theme::action_button(ui, i18n::tr("静音"), false, 28.0).clicked() {
                let (old, new) = self.change_override(OverrideChoice::Quiet);
                apply_override_effect(&self.nct, cfg, &reading.temps, snap, old, new);
                self.toast = Some((save_toast(cfg, i18n::tr("已静音（40%）").into()), Instant::now()));
            }
            if theme::action_button(ui, i18n::tr("全速"), false, 28.0).clicked() {
                let (old, new) = self.change_override(OverrideChoice::Full);
                apply_override_effect(&self.nct, cfg, &reading.temps, snap, old, new);
                self.toast = Some((save_toast(cfg, i18n::tr("已全速（100%）").into()), Instant::now()));
            }
            if theme::action_button(ui, i18n::tr("恢复 BIOS"), false, 28.0).clicked() {
                let (old, new) = self.change_override(OverrideChoice::Restore);
                apply_override_effect(&self.nct, cfg, &reading.temps, snap, old, new);
                self.restore_all_auto(cfg, ovr);
                self.toast = Some((save_toast(cfg, i18n::tr("已交还 BIOS 控制").into()), Instant::now()));
            }
            if crate::config::fan_control_locked() {
                if theme::action_button(ui, i18n::tr("仍然启用（风险自负）"), false, 28.0).clicked() {
                    cfg.allow_laptop_fan_control = true;
                    crate::config::apply_laptop_lockout(cfg);
                    self.toast = Some((
                        save_toast(cfg, i18n::tr("已允许在便携设备上控制风扇（风险自负）").into()),
                        Instant::now(),
                    ));
                    glog("laptop fan control enabled by user");
                }
            }
            // Identify: 3 s full-speed pulse
            if theme::action_button(ui, i18n::tr("识别"), false, 28.0).clicked() {
                *self.pulse.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((sel, Instant::now() + Duration::from_secs(3)));
                self.toast = Some((
                    i18n::trf(
                        "{}:满速 3 秒 —— 注意听/看是哪一个",
                        &[&channel_display_name(&cfg.channels[sel])],
                    ),
                    Instant::now(),
                ));
            }
            // Hardware capability / first-run info in a collapsible drawer.
            if let Some(rows) = capability {
                let drawer = egui::CollapsingHeader::new(
                    theme::micro(i18n::tr("硬件能力"), tk.muted),
                )
                .id_salt("capability-drawer")
                .show(ui, |ui| {
                    for row in rows {
                        ui.horizontal(|ui| {
                            theme::status_badge(
                                ui,
                                if row.ok { "✓" } else { "–" },
                                if row.ok { tk.silver } else { tk.line_dim },
                            );
                            ui.label(theme::label(&row.name, tk.fg));
                            ui.label(theme::label(&row.detail, tk.fg_soft));
                        });
                    }
                    if theme::chip(ui, i18n::tr("知道了"), false).clicked() {
                        cfg.first_run_done = true;
                        self.toast = Some((
                            save_toast(cfg, i18n::tr("开始使用提示已关闭").into()),
                            Instant::now(),
                        ));
                    }
                });
                let _ = drawer;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (dr, dresp) =
                    ui.allocate_exact_size(egui::vec2(12.0, 28.0), egui::Sense::hover());
                ui.painter().circle_filled(dr.center(), 3.0, *health_dot);
                dresp.on_hover_text(exp_tip);
            });
        });
    }

}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let wgpu_active = frame.wgpu_render_state().is_some();
        // Publish this attempt's context for the tray / sentinel threads, so a
        // renderer fallback is picked up without restarting those threads.
        *self.ctx_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx.clone());
        // ---- first-frame settle (once): zoom, then fill the work area ----
        // `apply_ui_scale` ran before the window reported its real DPI, so the
        // zoom factor was derived from native = 1.0. Re-apply now that the real
        // value is known, then let `fit_window` size the panel — done here, not
        // in the channel stage, so every tab starts on a full-size window.
        if !self.window_fitted {
            self.window_fitted = true;
            apply_ui_scale(ctx, self.cfg.lock().unwrap_or_else(|e| e.into_inner()).ui_scale);
        }
        self.fit_window(ctx);
        // graceful maintenance stop: exit through the normal path (daemon
        // takes over) so the driver is released cleanly; the config file is
        // deliberately left as-is on disk during a maintenance exit
        let stop_req = gui_stop_sentinel_path();
        if stop_req.exists() {
            let _ = std::fs::remove_file(&stop_req);
            self.maintenance_exit.store(true, Ordering::Relaxed);
            glog("stop request received — exiting for maintenance");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        if let Some(due) = self.rgb_save_at {
            if Instant::now() >= due {
                self.rgb_save_at = None;
                if !self.maintenance_exit.load(Ordering::Relaxed) {
                    self.flush_rgb_save();
                }
            }
        }

        // frame-local working copies; published back at the end of the frame
        let mut cfg: AppConfig = self.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // Set by the discrete "make it take effect now" controls (enabled /
        // protected / mode / temperature source): the control loop in this
        // process sees the frame-local copy through the shared Arc, but a
        // running daemon only reloads the file on mtime, and a saved file is
        // what survives a crash. Curve points and numeric knobs keep the
        // explicit save — committing a half-dragged curve would push it to
        // the fans mid-drag.
        let mut quick_save = false;
        // Any channel the user actually puts under control (enabled + a mode
        // other than Auto) means the first-run card has served its purpose.
        if !cfg.first_run_done
            && cfg
                .channels
                .iter()
                .any(|c| c.enabled && !matches!(c.mode, FanMode::Auto))
        {
            cfg.first_run_done = true;
            let _ = cfg.save();
        }
        // profile switch requested from the tray menu — applied here so the
        // frame-local copy and the end-of-frame publish-back agree
        let req = self.profile_req.swap(255, Ordering::Relaxed);
        if req != 255 {
            cfg.profile = match req {
                0 => FanProfile::Standard,
                1 => FanProfile::Gaming,
                2 => FanProfile::Server,
                _ => cfg.profile,
            };
            let msg = match cfg.profile {
                FanProfile::Standard => i18n::tr("已切回标准模式").to_string(),
                FanProfile::Gaming => i18n::tr("游戏模式：曲线按 +5°C 提前响应").to_string(),
                FanProfile::Server => i18n::tr("服务器模式：缓跟随（限速+迟滞+平滑）").to_string(),
            };
            self.toast = Some((save_toast(&cfg, msg), Instant::now()));
        }
        let mut ovr: FanOverride = *self.ovr.lock().unwrap_or_else(|e| e.into_inner());

        let (
            reading,
            core_temps,
            sys,
            chip,
            fans,
            age,
            last_update,
            targets,
            hist,
            failing,
            safe_channels,
            write_failing,
        ) = {
            let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                s.reading.clone(),
                s.core_temps.clone(),
                s.sys,
                s.chip.clone(),
                s.fans,
                s.last_update.elapsed().as_secs_f32(),
                s.last_update,
                s.targets,
                s.hist.clone(),
                s.failing,
                s.safe_channels,
                s.write_failing,
            )
        };
        // GPU / drive / CPU-power producers all come from the telemetry hub,
        // stamped with the time each reading was actually taken.
        let snap = self.tel.snapshot();
        let drive_temps: Vec<(usize, f32)> = snap
            .drives
            .iter()
            .map(|(i, t, _)| (*i, *t))
            .collect();

        // The animation clock runs only while someone can actually see it:
        // visible AND focused. Everything else repaints at 1 fps with the icons
        // frozen (numbers still update) — an unfocused or tray-resident panel
        // used to keep redrawing at 30 fps.
        // eframe makes the window visible once the first frame has been
        // painted (eframe::native::epi_integration::post_rendering: "we keep
        // hidden until we've painted something"). The glow backend never
        // painted that frame while hidden, so a tray/autostart instance was
        // simply invisible; the wgpu backend does paint it, so the panel
        // popped up on every logon and rendered at 30 fps (~14 % of a core,
        // measured). Ask to hide again on that first frame: eframe applies the
        // command in the same frame, right after it has shown the window.
        let force_hide = self.start_hidden && self.hidden.load(Ordering::Relaxed);
        if force_hide {
            self.start_hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        // On the hide-again frame the window may have grabbed focus just
        // before the command took effect: do not let the self-heal below read
        // that as "the user brought the panel up".
        let focused = !force_hide && ctx.input(|i| i.viewport().focused.unwrap_or(false));
        // self-heal: a focused window is definitionally not hidden, no matter
        // which path brought it back (tray click, focus_existing_window from a
        // second launch, OS restore) — otherwise it would render at 1 fps with
        // the icons frozen while plainly visible on screen
        if focused {
            self.hidden.store(false, Ordering::Relaxed);
        }
        let animating = !self.hidden.load(Ordering::Relaxed) && focused;
        // "Reduce motion" freezes the fan icons too: stop advancing the clock
        // rather than passing 0 to every call site, so the phase also does not
        // jump when the switch is toggled back off.
        if animating && !theme::reduce_motion() {
            self.spin_phase += ctx.input(|i| i.stable_dt).min(0.1);
        }
        let _spin_t = if theme::reduce_motion() { 0.0 } else { self.spin_phase };
        // boot ceremony runs on the wall clock: focus must never hold the UI
        // hostage

        // Intercept the window X button: closing the window must NEVER kill
        // the control loop (the fan duty is being written from this process).
        // Cancel the close and hide to the tray instead — the tray menu's
        // 退出 remains the real exit. The maintenance sentinel and the tray
        // quit both send ViewportCommand::Close themselves; eframe delivers
        // that as close_requested too, so they must bypass this intercept via
        // the explicit-exit flag.
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.maintenance_exit.load(Ordering::Relaxed)
                || self.user_quit.load(Ordering::Relaxed)
            {
                // let the close through — the maintenance sentinel or the
                // tray menu asked for it
            } else {
                // X means "put the window away, keep the fans running": cancel
                // the close and hide to the tray — no taskbar residue. The
                // tray click was verified end-to-end (UIPI filter + win32
                // wake), and the exe itself can bring the window back via
                // focus_existing_window, so hiding cannot strand anyone. The
                // tray menu's 退出 remains the real quit.
                self.hidden.store(true, Ordering::Relaxed);
                glog("close intercepted — hiding to tray");
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }


        // A2: accumulate one sample per fresh sensor reading, per channel.
        // Conservative by construction: `max_rpm` never resets, so a channel
        // that ever spun can never be marked "空接口".
        for (i, st) in self.chan_stats.iter_mut().enumerate() {
            if st.last_update == Some(last_update) {
                continue;
            }
            st.last_update = Some(last_update);
            st.samples = st.samples.saturating_add(1);
            let rpm = reading.fans_rpm.get(i).copied().flatten().unwrap_or(0.0);
            st.max_rpm = st.max_rpm.max(rpm);
            let duty = reading.controls_pct.get(i).copied().flatten().unwrap_or(0.0);
            st.peak_duty = st.peak_duty.max(duty);
            // same tick feeds the per-card duty sparkline (~96 s of trace)
            if let Some(h) = self.duty_hist.get_mut(i) {
                h.push_back(duty);
                while h.len() > 48 {
                    h.pop_front();
                }
            }
        }

        // temperature source keys offered by the UI (curve editor + algo settings)
        let mut all_sources: Vec<String> = Vec::new();
        if snap.gpu_samples.is_empty() {
            all_sources.push("gpu:0".to_string());
        } else {
            for g in &snap.gpu_samples {
                all_sources.push(format!("gpu:{}", g.index));
            }
        }
        all_sources.extend(reading.temps.iter().map(|(n, _)| format!("nct:{n}")));
        // ITE boards have no PECI; expose the MSR CPU temperature as a real
        // source so a channel can be bound to `cpu:0` (and the default PECI
        // key still resolves via the fallback in control::resolve).
        if !core_temps.is_empty() {
            all_sources.push("cpu:0".to_string());
        }
        for d in &snap.drive_infos {
            all_sources.push(format!("nvme:{}", d.index));
        }
        for c in &cfg.channels {
            if !c.source.is_empty() && !all_sources.contains(&c.source) {
                all_sources.push(c.source.clone());
            }
        }

        // alert banner: control-pass channel faults first (highest priority),
        // then the thermal alerts
        let mut alerts = channel_status_alerts(safe_channels, write_failing);
        alerts.extend(build_alerts(&reading.temps, &core_temps, &drive_temps));

        // power roll-up for the rail/instruments; the platform estimate is
        // fetched (borrowed from the cache) only right before the sensor rail
        // renders, so the mutable borrow does not span the rest of the frame
        let _measured = measured_power(&snap.cpu_power, &snap.gpu_samples);
        let _est_fans = self.nct.fan_count();

        // first-run capability checklist (plain data assembled once, drawn at
        // the top of the overview stage when the flag is still unset)
        let capability: Option<Vec<CapabilityRow>> = if !cfg.first_run_done {
            let (rgb_found, rgb_detail) = {
                let g = self.rgb.lock().unwrap_or_else(|e| e.into_inner());
                match g.as_ref() {
                    Some(eng) => (
                        true,
                        i18n::trf("已接管 · {} 段", &[&eng.profile().segments.len()]),
                    ),
                    None => (false, self.rgb_note.clone()),
                }
            };
            let cpu_temp_ok = cpu_temperature(&reading.temps, &core_temps).is_some();
            let gpu_name = snap.gpu_samples.first().map(|g| g.name.as_str());
            let font_name = theme::cjk_font_name();
            Some(capability_rows(
                self.nct.chip_name(),
                self.nct.fan_count(),
                cpu_temp_ok,
                &snap.cpu_name,
                &snap.cpu_power,
                snap.gpu_source,
                gpu_name,
                &snap.storage_summary,
                rgb_found,
                &rgb_detail,
                cfg.backend,
                font_name.as_deref(),
            ))
        } else {
            None
        };

        // Boot self-test log: written to the GUI log only, no visual overlay.
        if !theme::reduce_motion() {
            let armed = cfg
                .channels
                .iter()
                .filter(|c| c.managed() && matches!(c.mode, FanMode::Budget))
                .count();
            glog(&format!(
                "self-test: chip={chip} fans={fans:02} temps={} drives={} gpus={} budget_armed={armed} backend={}",
                reading.temps.len(),
                snap.drives.len(),
                snap.gpus.len(),
                backend_label(cfg.backend),
            ));
        }

        // ------- THERMAL CORE v2: 3-zone responsive instrument -------
        // One top bar, one sensor rail, one stage. The single pure-white
        // anchor is the operable 270° core; everything else recedes into
        // grey and 1 px hairlines.
        let tk = theme::t();
        let (clock, _dateline) = clock_strings();
        let shown = self
            .nct
            .fan_count()
            .min(cfg.channels.len())
            .min(reading.fans_rpm.len())
            .min(reading.controls_pct.len())
            .min(targets.len());
        if self.selected_fan >= shown && shown > 0 {
            self.selected_fan = shown - 1;
        }
        let sel = self.selected_fan.min(shown.saturating_sub(1));
        let cpu_t = cpu_temperature(&reading.temps, &core_temps);
        // G6: reserve red for stale data and critical alerts; ordinary warnings
        // (65 C drive, 85 C CPU, safe duty) are amber, per the color budget.
        let health_bad = !alerts.is_empty() || age >= 3.0;
        let health_dot = if age >= 3.0 {
            hot()
        } else if alerts.iter().any(|a| a.contains("85") || a.contains(&i18n::tr("写入失败"))) {
            hot()
        } else if !alerts.is_empty() {
            warn()
        } else {
            silver()
        };
        let health_tip = if !alerts.is_empty() {
            alerts.join(" · ")
        } else if age >= 3.0 {
            i18n::tr("数据未更新").to_string()
        } else {
            i18n::trf("{} · {} 路通道 · 正常", &[&chip, &format!("{shown}")])
        };
        let exp_tip = if self.nct.is_experimental() {
            format!("{}\n{}", i18n::tr("实验性芯片支持：未在真机验证"), health_tip)
        } else {
            health_tip.clone()
        };

        // ---- Zone 1: 48 px top bar, 1 px bottom hairline ----
        egui::TopBottomPanel::top("topbar")
            .frame(
                egui::Frame::none()
                    .fill(tk.bg)
                    .inner_margin(egui::Margin::symmetric(16.0, 8.0))
                    .stroke(egui::Stroke::new(1.0_f32, tk.hair)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(theme::space::HEADER - 16.0);
                    ui.label(theme::tracked(
                        i18n::tr("fan-tune · 风扇调校"),
                        theme::size::NUM,
                        theme::Weight::SemiBold,
                        text(),
                        theme::track::WORDMARK,
                    ));
                    ui.add_space(theme::space::COL);
                    for (v, _num, name) in View::all() {
                        if theme::tab_chip(ui, name, self.view == v, 26.0).clicked() {
                            self.switch_view(v, animating);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 6 px health dot (hover: chip / port / experimental warning)
                        let (dr, dresp) =
                            ui.allocate_exact_size(egui::vec2(12.0, 26.0), egui::Sense::hover());
                        ui.painter()
                            .circle_filled(egui::pos2(dr.center().x, dr.center().y), 3.0, health_dot);
                        dresp.on_hover_text(&exp_tip);
                        ui.add_space(theme::space::UNIT);
                        ui.label(theme::num(
                            &clock,
                            theme::size::MICRO,
                            theme::Weight::Regular,
                            tk.muted,
                        ));
                        ui.add_space(theme::space::COL);
                        for (p, label, tip) in [
                            (FanProfile::Standard, i18n::tr("标准"), i18n::tr("每条通道按自己的设置运行")),
                            (FanProfile::Gaming, i18n::tr("游戏"), i18n::tr("更早响应：曲线按 +5°C 提前拉")),
                            (FanProfile::Server, i18n::tr("服务器"), i18n::tr("缓跟随 + 85°C 保护")),
                        ] {
                            let on = cfg.profile == p;
                            if theme::tab_chip(ui, label, on, 26.0)
                                .on_hover_text(tip)
                                .clicked()
                                && !on
                            {
                                cfg.profile = p;
                                let msg = match p {
                                    FanProfile::Standard => i18n::tr("已切回标准模式").to_string(),
                                    FanProfile::Gaming => i18n::tr("游戏模式：曲线按 +5°C 提前响应").to_string(),
                                    FanProfile::Server => i18n::tr("服务器模式：缓跟随（限速+迟滞+平滑）").to_string(),
                                };
                                self.toast = Some((save_toast(&cfg, msg), Instant::now()));
                            }
                        }
                        ui.add_space(theme::space::COL);
                    });
                });
            });

        // ---- Zone 2: responsive sensor rail, clamp(184, 21vw, 248) ----
        let win_w = ctx.screen_rect().width();
        let rail_w = (win_w * 0.21).clamp(184.0, 248.0);
        egui::SidePanel::left("rail")
            .resizable(false)
            .exact_width(rail_w)
            .frame(
                egui::Frame::none()
                    .fill(tk.panel)
                    .inner_margin(egui::Margin::symmetric(16.0, 12.0))
                    .stroke(egui::Stroke::new(1.0_f32, tk.hair)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                let primary =
                    |ui: &mut egui::Ui, label: &str, value: String, color: egui::Color32| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 28.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(theme::label(label, tk.fg_soft));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(theme::num(
                                        &value,
                                        theme::size::NUM,
                                        theme::Weight::Medium,
                                        color,
                                    ));
                                });
                            },
                        );
                    };
                let secondary =
                    |ui: &mut egui::Ui, label: &str, value: String, color: egui::Color32| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 22.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(theme::label(label, tk.muted));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(theme::label(&value, color));
                                });
                            },
                        );
                    };
                ui.label(theme::micro(i18n::tr("实时读数"), tk.muted));
                primary(
                    ui,
                    i18n::tr("CPU 温度"),
                    cpu_t.map(|t| format!("{t:.1}°")).unwrap_or_else(|| "—".into()),
                    cpu_t.map(temp_color).unwrap_or(text_dim()),
                );
                let gt = snap.gpu_samples.first().and_then(|g| g.temp_c);
                primary(
                    ui,
                    i18n::tr("显卡温度"),
                    gt.map(|t| format!("{t:.1}°")).unwrap_or_else(|| "—".into()),
                    gt.map(temp_color).unwrap_or(text_dim()),
                );
                let hot_nvme = snap
                    .drives
                    .iter()
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(_, t, _)| *t);
                primary(
                    ui,
                    i18n::tr("最热硬盘"),
                    hot_nvme.map(|t| format!("{t:.1}°")).unwrap_or_else(|| "—".into()),
                    hot_nvme.map(temp_color).unwrap_or(text_dim()),
                );

                ui.add_space(theme::space::UNIT);
                ui.label(theme::micro(i18n::tr("温度 / 电压"), tk.muted));
                secondary(
                    ui,
                    i18n::tr("CPU 功耗"),
                    snap.cpu_power.package_w.map(|w| format!("{w:.1} W")).unwrap_or_else(|| "—".into()),
                    tk.fg,
                );
                secondary(
                    ui,
                    i18n::tr("显卡功耗"),
                    gpu_power_total(&snap.gpu_samples).map(|w| format!("{w:.0} W")).unwrap_or_else(|| "—".into()),
                    tk.fg,
                );
                for (name, t) in &reading.temps {
                    secondary(ui, name, format!("{t:.1}°"), temp_color(*t));
                }
                for (name, v) in &reading.voltages {
                    secondary(ui, name, format!("{v:.3} V"), tk.muted);
                }
                if sys.cpu_load > 0.0 {
                    secondary(ui, i18n::tr("CPU 负载"), format!("{:.0}%", sys.cpu_load), tk.fg);
                }
                if sys.ram_total > 0.0 {
                    secondary(
                        ui,
                        i18n::tr("内存"),
                        format!("{:.1} / {:.0} GB", sys.ram_used, sys.ram_total),
                        tk.fg,
                    );
                }
                for i in 0..shown {
                    let rpm = reading.fans_rpm.get(i).copied().flatten();
                    let val = rpm.map(|r| format!("{r:.0} rpm")).unwrap_or_else(|| "—".into());
                    secondary(
                        ui,
                        &channel_display_name(&cfg.channels[i]),
                        val,
                        if i == sel { tk.silver } else { tk.muted },
                    );
                }

                ui.add_space(theme::space::UNIT);
                draw_history(ui, &hist);
                });
            });

        // ---- Zone 3: stage ----
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(tk.bg)
                    .inner_margin(egui::Margin::symmetric(16.0, 16.0)),
            )
            .show(ctx, |ui| match self.view {
                View::Channels => {
                    if shown == 0 {
                        ui.label(theme::label(i18n::tr("未检测到可控制的通道"), tk.fg_soft));
                    } else {
                        self.channels_stage(
                            ui,
                            ctx,
                            &mut cfg,
                            &reading,
                            &snap,
                            &targets,
                            &all_sources,
                            &core_temps,
                            &failing,
                            &safe_channels,
                            &write_failing,
                            capability.as_deref(),
                            sel,
                            shown,
                            animating,
                            wgpu_active,
                            &health_dot,
                            &exp_tip,
                            &mut quick_save,
                            &mut ovr,
                        );
                    }
                }
                View::Curve => {
                    let h = (ui.available_height() - 48.0).max(280.0);
                    self.curve_editor(ui, &mut cfg, &all_sources, h);
                }
                View::Lights => {
                    self.rgb_panel(ui);
                }
                View::Appearance => {
                    self.appearance_panel(ui, &mut cfg);
                }
            });

        // ------- publish frame-local edits -------
        // Overrides are NOT written back here: clicking a control transitions
        // the shared value under its lock (see `change_override`), so a tray
        // menu action landing mid-frame is never clobbered by this frame's
        // stale copy. The immediate hardware effect ran at the click site.
        // A discrete control was clicked: commit the frame-local copy to disk
        // right away so a daemon's mtime reload picks it up on its next pass
        // and the choice survives a crash without waiting for the save chip.
        // (Saved before the copy is moved into the shared Arc below.)
        if quick_save {
            let msg = save_toast(&cfg, i18n::tr("配置已保存（控制立即生效）").into());
            self.toast = Some((msg, Instant::now()));
        }
        *self.cfg.lock().unwrap_or_else(|e| e.into_inner()) = cfg;

        // ~30 fps while the window is visible (fan icons, duty bars and the
        // toast fade all animate); 1 fps while hidden to the tray — the
        // animation is invisible then and 30 fps would burn ~25% of a core
        // 30 fps while watched; "减少动效" drops the watched cadence to
        // 10 fps too — the sensor poll is 2 s, so numbers lose nothing and a
        // background-resident instance gets a real power lever
        let cadence_ms = if animating {
            if theme::reduce_motion() { 100 } else { 33 }
        } else {
            1000
        };
        ctx.request_repaint_after(Duration::from_millis(cadence_ms));

        // toast feedback (auto-dismiss 2.5s; 120ms fade-in, 250ms fade-out).
        // The inverted solid block: ink on top, page below, zero radius. The
        // fade maths is untouched — it rides the frame cadence above.
        let mut expired = false;
        if let Some((msg, t)) = &self.toast {
            let el = t.elapsed().as_secs_f32();
            if el < 2.5 {
                let fade = if el < 0.12 {
                    el / 0.12
                } else if el > 2.25 {
                    ((2.5 - el) / 0.25).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                egui::Area::new(egui::Id::new("toast"))
                    .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -28.0])
                    .order(egui::Order::Foreground)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(theme::t().fg.gamma_multiply(fade))
                            .rounding(egui::Rounding::ZERO)
                            .stroke(egui::Stroke::NONE)
                            .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(msg)
                                        .size(theme::size::BODY)
                                        .color(theme::t().bg.gamma_multiply(fade))
                                        .extra_letter_spacing(theme::track::LABEL),
                                );
                            });
                    });
            } else {
                expired = true;
            }
        }
        if expired {
            self.toast = None;
        }

        // Local-canvas view fade: opacity only, no deprecated layer transforms
        // (translate_layer / set_transform_layer) and no decorative overlays.
        if let Some(t0) = self.scan_at {
            let el = t0.elapsed().as_secs_f32();
            if !animating || theme::reduce_motion() || el >= 0.16 {
                self.scan_at = None;
            } else {
                let p = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::new("core-view-fade"),
                ));
                let alpha = (1.0 - el / 0.16).clamp(0.0, 1.0);
                let mut fade = p.clone();
                fade.set_opacity(alpha * 0.12);
                fade.rect_filled(ctx.screen_rect(), egui::Rounding::ZERO, tk.bg);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The banner and the light controller's `alert` input read the same
    /// function now, so this pins the one rule both of them follow.
    #[test]
    fn alerts_fire_at_the_documented_thresholds() {
        let cpu = |t: f32| vec![("PECI_0 (CPU)".to_string(), t)];
        assert!(build_alerts(&cpu(84.9), &[], &[]).is_empty());
        assert_eq!(build_alerts(&cpu(85.0), &[], &[]).len(), 1, "85 C is the CPU threshold");
        assert!(any_alert(&cpu(90.0), &[], &[]));

        // drives: index and temperature both appear in the message
        let hot = vec![(0usize, 65.0f32), (1, 40.0)];
        let a = build_alerts(&[], &[], &hot);
        assert_eq!(a.len(), 1);
        assert!(a[0].contains('0'), "names the drive: {a:?}");
        assert!(!a[0].contains('1'), "a cool drive is not reported");
    }

    /// A machine with no PECI reading at all must not warn — several boards
    /// route the CPU probe to a slot this code does not recognise, and a
    /// banner that fires on nothing is worse than one that never fires.
    #[test]
    fn no_peci_reading_means_no_cpu_alert() {
        let temps = vec![("SYSTIN".to_string(), 95.0), ("CPUTIN".to_string(), 90.0)];
        assert!(build_alerts(&temps, &[], &[]).is_empty());
    }

    /// On ITE boards there is no PECI; the MSR temperature (Tctl on AMD) is
    /// the real CPU reading and must drive both the banner and the display.
    #[test]
    fn msr_cpu_temperature_falls_back_when_no_peci_exists() {
        let core = vec![("Tctl".to_string(), 86.0f32)];
        assert_eq!(cpu_temperature(&[], &core), Some(86.0));
        assert_eq!(build_alerts(&[], &core, &[]).len(), 1);
        assert_eq!(
            cpu_temperature(&[("PECI_0 (CPU)".into(), 55.0)], &core),
            Some(55.0),
            "PECI wins when the chip actually provides it"
        );
    }

    /// Only the first argument after the exe path may be `daemon`. A directory
    /// called "daemon" (or a case variant) must never make a tray/GUI process
    /// look like the daemon — the old case-insensitive substring match did.
    #[test]
    fn daemon_cmdline_matches_only_the_daemon_argument() {
        assert!(is_daemon_cmdline(r#""C:\Program Files\fan-tune\fan-tune.exe" daemon"#));
        assert!(is_daemon_cmdline(r#""C:\Users\daemon\fan-tune.exe" daemon"#));
        assert!(is_daemon_cmdline(r"C:\fan-tune\fan-tune.exe daemon"));
        assert!(is_daemon_cmdline("  fan-tune.exe  daemon --extra"));
        assert!(is_daemon_cmdline("fan-tune.exe\tdaemon"));

        assert!(!is_daemon_cmdline(r#""C:\Users\daemon\fan-tune.exe" tray"#));
        assert!(!is_daemon_cmdline(r"C:\daemon\fan-tune.exe"));
        assert!(!is_daemon_cmdline("fan-tune.exe DAEMON"));
        assert!(!is_daemon_cmdline("fan-tune.exe --mode daemon"));
        assert!(!is_daemon_cmdline("fan-tune.exe daemonize"));
        assert!(!is_daemon_cmdline("fan-tune.exedaemon"));
        assert!(!is_daemon_cmdline(r#""C:\x\fan-tune.exe"daemon"#));
        assert!(!is_daemon_cmdline(r#""C:\x\fan-tune.exe"#));
        assert!(!is_daemon_cmdline(""));
    }

    /// A stop sentinel left over from an earlier run must not swallow a fresh
    /// launch; only a file written after this process started counts.
    #[test]
    fn stale_stop_sentinel_is_ignored_and_a_fresh_one_is_honoured() {
        let path = std::env::temp_dir().join(format!(
            "fan-tune-test-stop-{}.req",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "stop").unwrap();
        let now = std::time::SystemTime::now();
        assert!(
            stop_sentinel_is_fresh(&path, now - Duration::from_secs(10)),
            "a request written well after launch is honoured"
        );
        assert!(
            !stop_sentinel_is_fresh(&path, now + Duration::from_secs(10)),
            "a file predating the process is a leftover"
        );
        assert!(
            !stop_sentinel_is_fresh(&path, now - Duration::from_millis(300)),
            "within the 2 s timestamp tolerance still counts as old"
        );
        let _ = std::fs::remove_file(&path);
        assert!(
            !stop_sentinel_is_fresh(&path, now - Duration::from_secs(10)),
            "a missing sentinel is not a request"
        );
    }

    #[test]
    fn renderer_order_follows_the_config_preference() {
        assert_eq!(
            renderer_order(""),
            [eframe::Renderer::Wgpu, eframe::Renderer::Glow]
        );
        assert_eq!(
            renderer_order("wgpu"),
            [eframe::Renderer::Wgpu, eframe::Renderer::Glow]
        );
        assert_eq!(
            renderer_order("glow"),
            [eframe::Renderer::Glow, eframe::Renderer::Wgpu]
        );
        assert_eq!(renderer_name(eframe::Renderer::Wgpu), "wgpu");
        assert_eq!(renderer_name(eframe::Renderer::Glow), "glow");
    }

    #[test]
    fn channel_status_alerts_put_write_failures_before_safe_duty() {
        let mut safe = [false; FAN_COUNT];
        let mut write_failing = [false; FAN_COUNT];
        safe[2] = true;
        safe[0] = true;
        write_failing[1] = true;
        let a = channel_status_alerts(safe, write_failing);
        assert!(a[0].contains("通道 1 写入失败"), "write failure comes first: {a:?}");
        assert!(a[0].contains("风扇未受控制"));
        assert_eq!(a.len(), 3);
        assert!(a[1].contains("通道 0 温度源失效"));
        assert!(a[1].contains("安全占空 70%"));
        assert!(a[2].contains("通道 2 温度源失效"));
        assert!(channel_status_alerts([false; FAN_COUNT], [false; FAN_COUNT]).is_empty());
    }

    #[test]
    fn average_duty_uses_only_reporting_channels() {
        // 2 of 4 channels report; the old /len() divided by 4 and halved it
        let pcts = [Some(40.0), None, Some(60.0), None];
        assert_eq!(average_duty(&pcts), Some(50.0));
        assert_eq!(average_duty(&[Some(100.0)]), Some(100.0));
        assert_eq!(average_duty(&[None, None]), None);
        assert_eq!(average_duty(&[]), None);
    }

    #[test]
    fn measured_power_sums_only_reported_values() {
        let cpu = CpuPower { package_w: Some(50.0), ..Default::default() };
        let gpus = vec![
            GpuSample { power_w: Some(100.0), ..Default::default() },
            GpuSample { power_w: None, ..Default::default() },
            GpuSample { power_w: Some(25.5), ..Default::default() },
        ];
        let m = measured_power(&cpu, &gpus);
        assert_eq!(m.cpu_w, Some(50.0));
        assert_eq!(m.gpu_w, Some(125.5));
        assert_eq!(m.total_w, Some(175.5));

        // nothing measured -> no total, not a fake 0 W
        let none = measured_power(&CpuPower::default(), &[]);
        assert_eq!(none, PowerMeasured::default());

        // GPU-only still totals
        let gpu_only = measured_power(
            &CpuPower::default(),
            &[GpuSample { power_w: Some(42.0), ..Default::default() }],
        );
        assert_eq!(gpu_only.total_w, Some(42.0));
    }

    #[test]
    fn estimate_inputs_align_with_telemetry_and_smbios() {
        let facts = SystemFacts {
            chassis: crate::smbios::Chassis::Laptop,
            dimm_count: 2,
            installed_ram_gb: 16.0,
            ..Default::default()
        };
        let sys = SysInfo { ram_total: 32.0, ..Default::default() };
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_power.package_w = Some(45.0);
        snap.gpu_samples = vec![
            GpuSample {
                vendor: GpuVendor::Nvidia,
                power_w: Some(80.0),
                ..Default::default()
            },
            GpuSample {
                vendor: GpuVendor::Unknown,
                ..Default::default()
            },
        ];
        snap.drive_infos = vec![
            crate::nvme::DriveInfo { rated_max_power_w: Some(8.0), ..Default::default() },
            crate::nvme::DriveInfo { rated_max_power_w: None, ..Default::default() },
        ];
        let inputs = estimate_inputs(&facts, &sys, &snap, 5);
        assert_eq!(inputs.dimm_count, Some(2));
        assert_eq!(inputs.ram_gb, 32.0, "live RAM total wins over SMBIOS capacity");
        assert_eq!(inputs.drive_count, 2);
        assert_eq!(inputs.drive_rated_max_w, vec![8.0, UNRATED_DRIVE_W]);
        assert_eq!(inputs.fan_count, 5);
        assert_eq!(inputs.cpu_package_w, 45.0);
        assert_eq!(inputs.gpu_w, 80.0);
        assert!(inputs.has_discrete_gpu);
        assert!(inputs.is_laptop);

        // zero DIMM count -> None (capacity fallback inside estimate_platform)
        let no_dimms = SystemFacts { ..Default::default() };
        let inputs = estimate_inputs(&no_dimms, &SysInfo::default(), &TelemetrySnapshot::default(), 1);
        assert_eq!(inputs.dimm_count, None);
        assert_eq!(inputs.ram_gb, 0.0);
        assert!(!inputs.has_discrete_gpu);
        assert!(!inputs.is_laptop);
    }

    #[test]
    fn power_estimate_key_tracks_inputs() {
        let facts = SystemFacts::default();
        let sys = SysInfo::default();
        let mut snap = TelemetrySnapshot::default();
        snap.cpu_power.package_w = Some(20.0);
        let k = power_estimate_key(&facts, &sys, &snap, 3, None);
        assert_eq!(k, power_estimate_key(&facts, &sys, &snap, 3, None));

        let mut changed = snap.clone();
        changed.cpu_power.package_w = Some(25.0);
        assert_ne!(k, power_estimate_key(&facts, &sys, &changed, 3, None));

        let mut changed = snap.clone();
        changed.gpu_samples = vec![GpuSample { power_w: Some(80.0), ..Default::default() }];
        assert_ne!(k, power_estimate_key(&facts, &sys, &changed, 3, None));

        let mut changed = snap.clone();
        changed.drive_infos = vec![
            crate::nvme::DriveInfo { rated_max_power_w: Some(8.0), ..Default::default() },
        ];
        assert_ne!(k, power_estimate_key(&facts, &sys, &changed, 3, None));

        assert_ne!(k, power_estimate_key(&facts, &sys, &snap, 4, None));
        assert_ne!(k, power_estimate_key(&facts, &sys, &snap, 3, Some(Instant::now())));
    }

    #[test]
    fn capability_rows_report_missing_power_gpu_and_font() {
        let power_unsupported = CpuPower::default();
        let rows = capability_rows(
            "NCT6798D",
            5,
            false,
            "",
            &power_unsupported,
            GpuSource::None,
            None,
            "",
            false,
            "未接管：还没有 fantune-rgb.json",
            DriverBackend::Auto,
            None,
        );
        let find = |name: &str| rows.iter().find(|r| r.name == name).unwrap();
        assert_eq!(find("风扇芯片").detail, "NCT6798D · 5 通道");
        assert!(find("风扇芯片").ok);
        assert!(!find("CPU 温度").ok);
        assert!(!find("显卡").ok);
        assert!(!find("硬盘").ok);
        let cpu_power = find("CPU 功耗");
        assert!(!cpu_power.ok);
        assert_eq!(cpu_power.detail, "不支持");
        assert!(!find("灯效").ok);
        let font = find("中文字体");
        assert!(!font.ok);
        assert!(font.detail.contains("fonts/"), "actionable hint: {}", font.detail);

        let power_ok = CpuPower {
            package_w: Some(42.5),
            source: PowerSource::IntelRapl,
            ..Default::default()
        };
        let rows = capability_rows(
            "NCT6798D",
            5,
            true,
            "Intel Core i5",
            &power_ok,
            GpuSource::Nvml,
            Some("RTX 3070"),
            "2 drives",
            true,
            "已接管 · 2 段",
            DriverBackend::Pawnio,
            Some("msyh.ttc"),
        );
        let find = |name: &str| rows.iter().find(|r| r.name == name).unwrap();
        assert!(find("CPU 功耗").ok);
        assert!(find("CPU 功耗").detail.contains("42.5 W"));
        assert!(find("显卡").ok);
        assert!(find("显卡").detail.contains("RTX 3070"));
        assert!(find("中文字体").ok);
        assert_eq!(find("中文字体").detail, "msyh.ttc");
        assert_eq!(find("驱动后端").detail, "PawnIO");
    }

    #[test]
    fn override_after_click_toggles_and_switches() {
        use FanOverride::*;
        assert_eq!(override_after_click(None, OverrideChoice::Quiet), Quiet);
        assert_eq!(override_after_click(Quiet, OverrideChoice::Quiet), None);
        assert_eq!(override_after_click(Quiet, OverrideChoice::Full), Full);
        assert_eq!(override_after_click(Full, OverrideChoice::Full), None);
        assert_eq!(override_after_click(Full, OverrideChoice::Quiet), Quiet);
        assert_eq!(override_after_click(Full, OverrideChoice::Restore), None);
        assert_eq!(override_after_click(None, OverrideChoice::Restore), None);
    }

    #[test]
    fn curve_value_from_pointer_maps_and_clamps_to_axes() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(750.0, 500.0));
        assert_eq!(curve_value_from_pointer(egui::pos2(0.0, 500.0), rect), [20.0, 0.0]);
        assert_eq!(curve_value_from_pointer(egui::pos2(750.0, 0.0), rect), [95.0, 100.0]);
        let mid = curve_value_from_pointer(egui::pos2(375.0, 250.0), rect);
        assert!((mid[0] - 57.5).abs() < 1e-4);
        assert!((mid[1] - 50.0).abs() < 1e-4);
        // outside the rect clamps to the plot edges
        let out = curve_value_from_pointer(egui::pos2(-50.0, 999.0), rect);
        assert_eq!(out, [20.0, 0.0]);
        // degenerate rect never yields NaN
        let zero = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::ZERO);
        assert_eq!(curve_value_from_pointer(egui::pos2(10.0, 10.0), zero), [20.0, 0.0]);
    }

    #[test]
    fn pick_drag_point_finds_the_single_target_within_radius() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(750.0, 500.0));
        let pts = [[40.0, 40.0], [70.0, 80.0]];
        let p0 = curve_point_px(pts[0], rect);
        let p1 = curve_point_px(pts[1], rect);

        // empty space -> no target
        assert_eq!(
            pick_drag_point(&pts, egui::pos2(375.0, 250.0), rect, CURVE_HIT_RADIUS),
            None
        );
        // on point 0 (even slightly offset) -> point 0
        assert_eq!(
            pick_drag_point(&pts, p0 + egui::vec2(4.0, -3.0), rect, CURVE_HIT_RADIUS),
            Some(0)
        );
        // on point 1 -> point 1
        assert_eq!(
            pick_drag_point(&pts, p1, rect, CURVE_HIT_RADIUS),
            Some(1)
        );
        // outside the radius -> None
        assert_eq!(
            pick_drag_point(&pts, p0 + egui::vec2(CURVE_HIT_RADIUS + 1.0, 0.0), rect, CURVE_HIT_RADIUS),
            None
        );
        // degenerate rect / empty list
        let zero = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::ZERO);
        assert_eq!(pick_drag_point(&pts, egui::pos2(0.0, 0.0), zero, 10.0), None);
        assert_eq!(pick_drag_point(&[], p0, rect, 10.0), None);
    }

    #[test]
    fn curve_edit_target_is_cleared_only_by_relevant_deletions() {
        let edit = Some((1usize, 2usize));
        // deleting the edited point on the same channel clears the lock
        assert_eq!(curve_edit_after_delete(edit, 1, 2), None);
        // deleting an earlier point shifts the index -> also clears
        assert_eq!(curve_edit_after_delete(edit, 1, 0), None);
        // deleting a later point leaves the target valid
        assert_eq!(curve_edit_after_delete(edit, 1, 3), edit);
        // another channel's deletion leaves it valid
        assert_eq!(curve_edit_after_delete(edit, 2, 2), edit);
        assert_eq!(curve_edit_after_delete(None, 0, 0), None);
    }

    #[test]
    fn effective_lang_maps_config_codes_and_defaults_to_system() {
        let mut cfg = AppConfig::default();
        cfg.language = "zh".into();
        assert_eq!(effective_lang(&cfg), i18n::Lang::Zh);
        cfg.language = "en".into();
        assert_eq!(effective_lang(&cfg), i18n::Lang::En);
        cfg.language.clear();
        assert_eq!(effective_lang(&cfg), i18n::detect_system_language());
        // An unknown value behaves like the empty default.
        cfg.language = "klingon".into();
        assert_eq!(effective_lang(&cfg), i18n::detect_system_language());
    }

    /// Guard against a user-facing Chinese string slipping past `i18n::tr`.
    ///
    /// Scans the production part (before the test module) of every file that
    /// carries UI/CLI text for string literals containing CJK. Allowed:
    /// - the literal is the argument of `i18n::tr(...)` or `i18n::trf(...)`;
    /// - the line is a log call (glog / dlog / log.* / eprintln);
    /// - the explicit whitelist below (canonical data keys translated at their
    ///   display sites, const display tables, and factory profile content that
    ///   is file content by design).
    #[test]
    fn user_facing_chinese_strings_are_wrapped_in_i18n() {
        const WHITELIST: &[(&str, &str, &str)] = &[
            // ChipSpec name/note fields are const table data; `detect` and
            // `set_control_raw` wrap them with i18n::tr when shown.
            ("src/nct.rs", "name: \"未知型号（与其他芯片同 id/rev）\"", "ChipSpec display key, translated at use site"),
            ("src/nct.rs", "note: \"这颗芯片的 id", "ChipSpec display key, translated at use site"),
            ("src/nct.rs", "name: \"NCT668x（EC 空间访问）\"", "ChipSpec display key, translated at use site"),
            ("src/nct.rs", "note: \"这一代芯片", "ChipSpec display key, translated at use site"),
            ("src/nct.rs", "name: \"无风扇控制寄存器的老芯片\"", "ChipSpec display key, translated at use site"),
            ("src/nct.rs", "note: \"这颗芯片没有", "ChipSpec display key, translated at use site"),
            // Output names are const table data; messages and the panel wrap
            // them via controller::output_name / i18n::tr.
            ("src/rgb/controller.rs", "name: \"ARGB 通道 1\"", "Output display key, translated at use site"),
            ("src/rgb/controller.rs", "name: \"ARGB 通道 2\"", "Output display key, translated at use site"),
            // Factory profile content: written into fantune-rgb.json and kept
            // as data (the brief allows these to stay Chinese).
            ("src/rgb/profile.rs", "Segment::new(\"ARGB 通道 1（待识别）\"", "factory profile content"),
            ("src/rgb/profile.rs", "Segment::new(\"ARGB 通道 2（待识别）\"", "factory profile content"),
            ("src/rgb/profile.rs", "board: \"铭瑄 B760M", "factory profile content"),
            // Theme display names are const table data; the appearance panel
            // wraps them with i18n::tr when it renders the picker.
            ("src/ui/theme.rs", "name: \"原版 · 橙\"", "Theme display key, translated at use site"),
            ("src/ui/theme.rs", "name: \"银蓝 · 仪器\"", "Theme display key, translated at use site"),
            ("src/ui/theme.rs", "name: \"石墨 · 中性\"", "Theme display key, translated at use site"),
            ("src/ui/theme.rs", "name: \"炭火 · 暖调\"", "Theme display key, translated at use site"),
            ("src/ui/theme.rs", "name: \"青碧 · 冷光\"", "Theme display key, translated at use site"),
            ("src/ui/theme.rs", "name: \"纸白 · 日光\"", "Theme display key, translated at use site"),
            // Canonical field keys: cached language-neutral and translated at
            // display time through nvme::field_label.
            ("src/nvme.rs", "pub const FIELD_LIFE", "canonical field key, translated by field_label"),
            ("src/nvme.rs", "pub const FIELD_POWER_ON", "canonical field key, translated by field_label"),
            ("src/nvme.rs", "pub const FIELD_WRITTEN", "canonical field key, translated by field_label"),
        ];
        const FILES: &[&str] = &[
            "src/ui/mod.rs",
            "src/ui/theme.rs",
            "src/config.rs",
            "src/nct.rs",
            "src/driver.rs",
            "src/nvme.rs",
            "src/rgb/mod.rs",
            "src/rgb/controller.rs",
            "src/rgb/effects.rs",
            "src/rgb/profile.rs",
            "src/rgb/transport.rs",
            "src/bin/rgb-tool.rs",
        ];

        fn is_cjk(c: char) -> bool {
            ('\u{4e00}'..='\u{9fff}').contains(&c)
        }
        fn strip_tests(text: &str) -> &str {
            let mut offset = 0usize;
            let mut lines = text.split_inclusive('\n').peekable();
            while let Some(line) = lines.next() {
                if line.trim() == "#[cfg(test)]" {
                    if lines.peek().is_some_and(|n| n.trim_start().starts_with("mod ")) {
                        return &text[..offset];
                    }
                }
                offset += line.len();
            }
            text
        }

        let mut leftovers: Vec<String> = Vec::new();
        for rel in FILES {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"));
            let production = strip_tests(&text);
            let bytes = production.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                // line comment
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                // block comment
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                // raw string r"..." / r#"..."#
                if bytes[i] == b'r' && i + 1 < bytes.len() && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') {
                    let mut j = i + 1;
                    let mut hashes = 0usize;
                    while j < bytes.len() && bytes[j] == b'#' {
                        hashes += 1;
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        let quote_pos = j;
                        let start = j + 1;
                        j += 1;
                        while j < bytes.len() {
                            let is_end = bytes[j] == b'"'
                                && (0..hashes).all(|k| j + 1 + k < bytes.len() && bytes[j + 1 + k] == b'#');
                            if is_end {
                                break;
                            }
                            j += 1;
                        }
                        let end = j.min(bytes.len());
                        let lit = &production[start..end];
                        if lit.chars().any(is_cjk) {
                            check_literal(rel, production, quote_pos, &lit, WHITELIST, &mut leftovers);
                        }
                        i = (j + 1 + hashes).min(bytes.len());
                        continue;
                    }
                }
                // normal string
                if bytes[i] == b'"' {
                    let quote_pos = i;
                    let start = i + 1;
                    let mut j = i + 1;
                    while j < bytes.len() {
                        if bytes[j] == b'\\' {
                            j += 2;
                            continue;
                        }
                        if bytes[j] == b'"' {
                            break;
                        }
                        j += 1;
                    }
                    let end = j.min(bytes.len());
                    let lit = &production[start..end];
                    if lit.chars().any(is_cjk) {
                        check_literal(rel, production, quote_pos, &lit, WHITELIST, &mut leftovers);
                    }
                    i = (j + 1).min(bytes.len());
                    continue;
                }
                // char literal / lifetime
                if bytes[i] == b'\'' {
                    if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
                        i += 3;
                        continue;
                    }
                    if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                        i += 4;
                        continue;
                    }
                }
                i += 1;
            }
        }

        fn check_literal(
            rel: &str,
            text: &str,
            quote_pos: usize,
            lit: &str,
            whitelist: &[(&str, &str, &str)],
            leftovers: &mut Vec<String>,
        ) {
            let before = text[..quote_pos].trim_end();
            if before.ends_with("tr(") || before.ends_with("trf(") {
                return;
            }
            let line_start = text[..quote_pos].rfind('\n').map_or(0, |p| p + 1);
            let line_end = text[quote_pos..].find('\n').map_or(text.len(), |p| quote_pos + p);
            let line = &text[line_start..line_end];
            // Look back to the previous statement boundary so a multi-line
            // `glog(&format!(...))` argument is recognised too.
            let ctx_start = text[..quote_pos]
                .rfind(';')
                .map_or(quote_pos.saturating_sub(1500), |p| p + 1)
                .max(quote_pos.saturating_sub(1500));
            let ctx = &text[ctx_start..line_end];
            let log_context = ctx.contains("glog(")
                || ctx.contains("dlog(")
                || ctx.contains("log.")
                || ctx.contains("eprintln!");
            if log_context {
                return;
            }
            if whitelist.iter().any(|(f, needle, _)| *f == rel && line.contains(needle)) {
                return;
            }
            let line_no = text[..quote_pos].matches('\n').count() + 1;
            leftovers.push(format!("{rel}:{line_no}: {:?}", lit.chars().take(60).collect::<String>()));
        }

        assert!(
            leftovers.is_empty(),
            "unwrapped user-facing Chinese literals:\n  {}",
            leftovers.join("\n  ")
        );
    }
}
