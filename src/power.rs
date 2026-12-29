//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//! CPU power via RAPL MSRs and a whole-platform draw estimate.
//!
//! Two halves:
//!
//! * **Measurement** ([`CpuPowerSampler`]): the Intel/AMD RAPL energy counters
//!   are 32-bit monotonic registers read through the ring-0 driver; watts come
//!   from differencing two reads over their wall time. Everything is decoded
//!   from bit fields that were verified against the Linux kernel's
//!   `drivers/powercap/intel_rapl_msr.c` + `arch/x86/include/asm/msr-index.h`,
//!   `tools/power/x86/turbostat/turbostat.c` and LibreHardwareMonitor's
//!   `IntelCpu.cs` / `Amd17Cpu.cs` (sources listed at each constant).
//! * **Estimate** ([`estimate_platform`]): the parts a sensor cannot reach
//!   (RAM, drives, board, fans) priced with conservative, industry-common
//!   coefficients, plus the measured CPU/GPU draw and an 80Plus-Gold-level
//!   wall-draw conversion.
//!
//! The Intel path was developed on a real machine (i5-12600KF); **the AMD path
//! is ported from LibreHardwareMonitor/turbostat and has NOT been verified on
//! AMD silicon** — its first live reading is the verification step. Reading
//! MSRs requires the driver to be up; without it every read fails and the
//! sampler degrades to `source: None` with all fields None. No panic paths.

// Consumed by telemetry.rs (CPU power pane) and the platform-estimate pane of
// the integration pass; until every field has a reader, keep the API quiet.
#![allow(dead_code)]

use std::time::{Duration, Instant};

use crate::driver::Driver;

// ---------------------------------------------------------------------------
// MSR addresses — every one checked against the kernel headers
// ---------------------------------------------------------------------------

/// IA32_RAPL_POWER_UNIT (kernel msr-index.h: `MSR_RAPL_POWER_UNIT 0x00000606`).
const MSR_RAPL_POWER_UNIT: u32 = 0x606;
/// `MSR_PKG_POWER_LIMIT 0x00000610` — PL1/PL2 live here, NOT in 0x638 (that is
/// MSR_PP0_POWER_LIMIT; an earlier draft of this module had them swapped —
/// the kernel header settles it).
const MSR_PKG_POWER_LIMIT: u32 = 0x610;
/// `MSR_PKG_ENERGY_STATUS 0x00000611` — whole-package energy, bits 31:0.
const MSR_PKG_ENERGY_STATUS: u32 = 0x611;
/// `MSR_PKG_POWER_INFO 0x00000614` — thermal spec / min / max power.
const MSR_PKG_POWER_INFO: u32 = 0x614;
/// `MSR_DRAM_ENERGY_STATUS 0x00000619` — memory domain (mostly servers/HEDT).
const MSR_DRAM_ENERGY_STATUS: u32 = 0x619;
/// `MSR_PP0_ENERGY_STATUS 0x00000639` — core rail (all physical cores).
const MSR_PP0_ENERGY_STATUS: u32 = 0x639;
/// `MSR_PP1_ENERGY_STATUS 0x00000641` — graphics rail (iGPU); absent without
/// an iGPU, which the zero-delta retirement below turns into None.
const MSR_PP1_ENERGY_STATUS: u32 = 0x641;

/// `MSR_AMD_RAPL_POWER_UNIT 0xc0010299` (kernel msr-index.h; LibreHardwareMonitor
/// Amd17Cpu.cs `MSR_PWR_UNIT`).
const AMD_MSR_RAPL_POWER_UNIT: u32 = 0xC001_0299;
/// `MSR_AMD_PKG_ENERGY_STATUS 0xc001029b` — package energy, bits 31:0.
const AMD_MSR_PKG_ENERGY_STATUS: u32 = 0xC001_029B;
/// `MSR_AMD_CORE_ENERGY_STATUS 0xc001029a` — defined but deliberately unused:
/// on Zen this counter is PER-CORE (turbostat flags AMD as
/// `has_per_core_rapl`), so one unpinned read returns an arbitrary single core,
/// which must not be presented as a package-wide "cores" wattage.
const AMD_MSR_CORE_ENERGY_STATUS: u32 = 0xC001_029A;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Which measurement path produced the reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PowerSource {
    IntelRapl,
    AmdRapl,
    /// No usable source (unsupported CPU, or the driver is not up).
    #[default]
    None,
}

/// One CPU power reading. Every field can be None independently: domains are
/// optional hardware (no iGPU → no graphics plane; desktop boards often lack
/// the DRAM plane), and limits can be locked at 0 by the firmware.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpuPower {
    /// Whole-package draw in W (PKG energy counter, Intel and AMD).
    pub package_w: Option<f32>,
    /// Core-rail draw in W (PP0 on Intel). None on AMD: the Zen core counter
    /// is per-core, and summing it needs a per-core affinity sweep.
    pub cores_w: Option<f32>,
    /// DRAM domain in W — most consumer desktops answer 0 → retired to None.
    pub dram_w: Option<f32>,
    /// iGPU domain in W — None without an iGPU.
    pub graphics_w: Option<f32>,
    /// Thermal spec power from MSR_PKG_POWER_INFO (Intel only).
    pub tdp_w: Option<f32>,
    /// Long-term power limit PL1 from MSR_PKG_POWER_LIMIT bits 14:0 (enable
    /// bit 15). Intel only.
    pub pl1_w: Option<f32>,
    /// Short-term power limit PL2 from MSR_PKG_POWER_LIMIT bits 46:32 (enable
    /// bit 47). Intel only.
    pub pl2_w: Option<f32>,
    pub source: PowerSource,
}

// ---------------------------------------------------------------------------
// CPU identity
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vendor {
    Intel,
    Amd,
    /// Neither GenuineIntel nor AuthenticAMD — treated as unsupported rather
    /// than pretending the Intel MSRs mean anything there.
    Other,
}

#[cfg(target_arch = "x86_64")]
fn is_genuine_intel() -> bool {
    // CPUID leaf 0 — cannot cause UB on any input (same rationale as
    // cpu.rs's cpu_vendor_is_amd).
    let r = std::arch::x86_64::__cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&r.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&r.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&r.ecx.to_le_bytes());
    &vendor == b"GenuineIntel"
}

#[cfg(not(target_arch = "x86_64"))]
fn is_genuine_intel() -> bool {
    false
}

/// CPUID brand string (leaves 0x80000002..0x80000004), e.g.
/// "12th Gen Intel(R) Core(TM) i5-12600KF". Empty when the CPU predates the
/// extended leaf or the architecture is not x86_64.
#[cfg(target_arch = "x86_64")]
fn brand_string() -> String {
    // The extended brand leaves exist since CPUID 0x80000000 max >= 8000_0004h
    // (every CPU this program targets); check anyway rather than trust it.
    if std::arch::x86_64::__cpuid(0x8000_0000).eax < 0x8000_0004 {
        return String::new();
    }
    let mut raw = [0u8; 48];
    for (i, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
        let r = std::arch::x86_64::__cpuid(leaf);
        for (j, v) in [r.eax, r.ebx, r.ecx, r.edx].into_iter().enumerate() {
            raw[(i * 16 + j * 4)..(i * 16 + j * 4 + 4)].copy_from_slice(&v.to_le_bytes());
        }
    }
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end])
        .split_whitespace()
        .collect::<Vec<&str>>()
        .join(" ")
}

#[cfg(not(target_arch = "x86_64"))]
fn brand_string() -> String {
    String::new()
}

// ---------------------------------------------------------------------------
// Pure RAPL decode + differencing (tested)
// ---------------------------------------------------------------------------

/// Decode IA32_RAPL_POWER_UNIT into (power unit W, energy unit J).
///
/// Bit layout — verified in the kernel's intel_rapl_msr.c:
/// `POWER_UNIT_OFFSET 0x00 / GENMASK(3,0)`, `ENERGY_UNIT_OFFSET 0x08 /
/// GENMASK(12,8)`, `TIME_UNIT_OFFSET 0x10 / GENMASK(19,16)`, and in turbostat:
/// `rapl_power_units = 1.0/(1 << (msr & 0xF))`,
/// `rapl_energy_units = 1.0/(1 << (msr >> 8 & 0x1F))`.
/// LibreHardwareMonitor's IntelCpu.cs agrees (`1.0f / (1 << ((eax >> 8) & 0x1F))`).
///
/// NOTE: the *power* unit is bits 3:0 and the *energy* unit bits 12:8 — the
/// module brief had them swapped; the kernel and turbostat settle it.
fn rapl_units(msr: u64) -> (f32, f32) {
    let pu = (msr & 0xF) as i32;
    let esu = ((msr >> 8) & 0x1F) as i32;
    (2.0f32.powi(-pu), 2.0f32.powi(-esu))
}

/// Same unit register on Zen (MSR 0xC0010299): turbostat's `rapl_probe_amd`
/// applies the identical shift/mask triple. On real Zen silicon ESU reads 16,
/// so one counter increment is 2^-16 J ≈ 15.3 µJ — the figure quoted in the
/// LibreHardwareMonitor Amd17Cpu.cs comment ("Unit 15.3 micro Joule per
/// increment (default)") and in the kernel perf rapl.c header.
fn amd_energy_unit(msr: u64) -> f32 {
    rapl_units(msr).1
}

/// Decode the static limits (all values in W):
///
/// * `limit_msr` = MSR_PKG_POWER_LIMIT (0x610): PL1 bits 14:0 with enable bit
///   15, PL2 bits 46:32 with enable bit 47 (kernel intel_rapl_msr.c:
///   `POWER_LIMIT1_MASK GENMASK(14,0)` / `POWER_LIMIT1_ENABLE BIT(15)` /
///   `POWER_LIMIT2_MASK GENMASK_ULL(46,32)` / `POWER_LIMIT2_ENABLE BIT_ULL(47)`).
/// * `info_msr` = MSR_PKG_POWER_INFO (0x614): thermal spec bits 14:0
///   (`POWER_INFO_THERMAL_SPEC_MASK`), min 30:16, max 46:32.
///
/// A limit whose enable bit is clear, or whose raw value is 0, is None — many
/// OEM firmwares leave PL2 disabled, and a 0 W "limit" would be a lie.
fn pkg_power_limits(
    limit_msr: u64,
    info_msr: u64,
    power_unit_w: f32,
) -> (Option<f32>, Option<f32>, Option<f32>) {
    let raw_w = |bits: u64| -> Option<f32> {
        if bits == 0 || !power_unit_w.is_finite() || power_unit_w <= 0.0 {
            return None;
        }
        let w = bits as f32 * power_unit_w;
        (w.is_finite() && w > 0.0).then_some(w)
    };
    let tdp = raw_w(info_msr & 0x7FFF);
    let pl1 = if limit_msr & (1 << 15) != 0 {
        raw_w(limit_msr & 0x7FFF)
    } else {
        None
    };
    let pl2 = if limit_msr & (1u64 << 47) != 0 {
        raw_w((limit_msr >> 32) & 0x7FFF)
    } else {
        None
    };
    (tdp, pl1, pl2)
}

/// Two reads closer together than this measure mostly quantization noise, not
/// power. The telemetry loop calls at ~1 s; this gate only catches double
/// polls.
const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(200);
/// A CPU package above this is not plausible on any machine the program
/// targets (an HEDT flagship all-core peaks around 400-500 W); a misjudged
/// wrap or a garbage register read exceeds it and is discarded.
const MAX_VALID_W: f32 = 2000.0;

/// Longest interval over which a 32-bit energy counter's modulo difference is
/// still exact: at [`MAX_VALID_W`] — the largest power we would ever accept —
/// one interval must not consume more than one full 2^32 sweep, otherwise
/// `wrapping_sub` aliases to an arbitrary (plausibly small) wattage. How much
/// wall clock a full sweep is depends on the counter's energy unit: Intel's
/// typical 61 µJ gives ~260 kJ (~131 s at the ceiling — suspend/resume
/// territory), but the 2^-16 J unit shared by Zen and newer Intel parts
/// reaches full scale at just 65 536 J (~33 s) — a busy package at a fixed
/// 120 s cap could wrap several times and pass as a quiet one. The cap is
/// therefore derived from the unit on every sample.
fn max_counter_interval(unit_j: f32) -> Duration {
    let full_scale_j = (u32::MAX as f64 + 1.0) * unit_j as f64;
    Duration::from_secs_f64(full_scale_j / MAX_VALID_W as f64)
}

/// One energy domain's differencing state.
#[derive(Clone, Copy)]
struct DomainState {
    /// (last raw counter, when it was taken) — the baseline the next accepted
    /// sample diffs against.
    prev: Option<(u32, Instant)>,
    /// Consecutive accepted deltas of exactly 0 (optional-domain probe).
    zero_streak: u32,
    /// Set permanently once the domain proved absent.
    dead: bool,
}

impl DomainState {
    fn new() -> Self {
        DomainState {
            prev: None,
            zero_streak: 0,
            dead: false,
        }
    }
}

/// Differencing for one 32-bit energy counter (pure, tested). Rules:
///
/// * first sample → None, `cur` becomes the baseline;
/// * register read failed → None, baseline untouched;
/// * `dt < 200 ms` → None, baseline untouched (the next sample diffs the full
///   span, keeping quantization noise out);
/// * wall clock stepped backwards (suspend/NTP) → re-baseline, None;
/// * the counter wraps modulo 2^32 — `wrapping_sub` is exact as long as one
///   interval consumes < 2^32 increments, which is guaranteed only while
///   `dt` stays under [`max_counter_interval`] (unit-dependent: ~131 s at
///   Intel's typical 61 µJ, only ~33 s at the 2^-16 J unit Zen and newer
///   Intel parts use); a longer interval (e.g. suspend/resume) makes the wrap
///   count ambiguous, so it re-baselines instead of turning a 32-bit wrap
///   into a fake power reading;
/// * non-finite or > [`MAX_VALID_W`] → None, baseline still advances: whatever
///   the counter holds *now* is the truth the next delta must start from.
fn counter_energy(
    prev: &mut Option<(u32, Instant)>,
    cur: Option<u32>,
    now: Instant,
    unit_j: f32,
) -> Option<f32> {
    let Some(c) = cur else {
        return None; // the register is gone (driver down) — keep the baseline
    };
    let Some((p, at)) = *prev else {
        *prev = Some((c, now));
        return None;
    };
    let Some(dt) = now.checked_duration_since(at) else {
        // clock went backwards: the old baseline would produce a negative dt
        *prev = Some((c, now));
        return None;
    };
    if dt < MIN_SAMPLE_INTERVAL {
        return None; // too fresh: keep the older baseline for a longer span
    }
    if dt > max_counter_interval(unit_j) {
        // Suspend/resume or a long stall: relative to this counter's energy
        // unit the interval is long enough that the 32-bit counter may have
        // wrapped more than once, so a modulo difference would be a
        // fabricated power reading. Re-baseline from here and return nothing.
        *prev = Some((c, now));
        return None;
    }
    *prev = Some((c, now));
    let watts = (c.wrapping_sub(p) as f64 * unit_j as f64) / dt.as_secs_f64();
    if !watts.is_finite() || watts as f32 > MAX_VALID_W {
        return None;
    }
    Some(watts as f32)
}

/// One domain's sample. `retire_on_zero` marks domains that may not exist on
/// this silicon: two consecutive deltas of exactly 0 W retire it for the
/// sampler's lifetime (DRAM/graphics planes that answer 0 forever on consumer
/// desktops). A non-zero delta resets the probe.
fn domain_power(
    state: &mut DomainState,
    cur: Option<u32>,
    now: Instant,
    unit_j: f32,
    retire_on_zero: bool,
) -> Option<f32> {
    let w = counter_energy(&mut state.prev, cur, now, unit_j);
    if retire_on_zero {
        match w {
            Some(0.0) => state.zero_streak += 1,
            Some(_) => state.zero_streak = 0,
            None => {}
        }
        if state.zero_streak >= 2 {
            state.dead = true;
        }
    }
    if state.dead {
        return None;
    }
    w
}

// ---------------------------------------------------------------------------
// CpuPowerSampler
// ---------------------------------------------------------------------------

/// Samples CPU power on a cadence. Holds the vendor/family identity, the
/// (once-cached) unit conversion and static limits, and one differencing state
/// per energy domain.
pub struct CpuPowerSampler {
    vendor: Vendor,
    family: u32,
    name: String,
    power_unit_w: Option<f32>,
    energy_unit_j: Option<f32>,
    pkg: DomainState,
    pp0: DomainState,
    dram: DomainState,
    pp1: DomainState,
    tdp_w: Option<f32>,
    pl1_w: Option<f32>,
    pl2_w: Option<f32>,
    /// True once 0x606 decoded successfully; PL1/PL2/TDP are retried on the
    /// next sample whenever one of their MSR reads fails transiently.
    units_ok: bool,
}

impl CpuPowerSampler {
    /// Identify the CPU via CPUID (vendor/family come from `crate::cpu`, the
    /// brand string from the extended leaf). Never fails; unsupported CPUs
    /// yield an empty `is_supported()`.
    pub fn new() -> CpuPowerSampler {
        // Vendor/family reuse cpu.rs's CPUID helpers — one canonical decode.
        let (vendor, family, name) = if crate::cpu::cpu_vendor_is_amd() {
            (Vendor::Amd, crate::cpu::cpu_family(), brand_string())
        } else if is_genuine_intel() {
            (Vendor::Intel, crate::cpu::cpu_family(), brand_string())
        } else {
            (Vendor::Other, 0, String::new())
        };
        CpuPowerSampler {
            vendor,
            family,
            name,
            power_unit_w: None,
            energy_unit_j: None,
            pkg: DomainState::new(),
            pp0: DomainState::new(),
            dram: DomainState::new(),
            pp1: DomainState::new(),
            tdp_w: None,
            pl1_w: None,
            pl2_w: None,
            units_ok: false,
        }
    }

    /// CPU brand string for the diagnostics pane ("" when unavailable).
    pub fn cpu_name(&self) -> String {
        self.name.clone()
    }

    /// Whether this CPU's vendor/family is expected to answer RAPL MSRs at
    /// all. Intel: family 6 (Sandy Bridge and everything after — RAPL client
    /// support starts there; older family-6 parts simply fail the MSR reads
    /// and degrade to None). AMD: Zen (family 0x17) and newer.
    pub fn is_supported(&self) -> bool {
        match self.vendor {
            Vendor::Intel => self.family == 6,
            Vendor::Amd => self.family >= 0x17,
            Vendor::Other => false,
        }
    }

    /// One sample. `now` is the caller's monotonic timestamp so the differencing
    /// and the caller's cadence stay consistent.
    pub fn sample(&mut self, driver: &Driver, now: Instant) -> CpuPower {
        let mut out = CpuPower::default();
        if !self.is_supported() {
            return out;
        }
        match self.vendor {
            Vendor::Intel => self.sample_intel(driver, now, &mut out),
            Vendor::Amd => self.sample_amd(driver, now, &mut out),
            Vendor::Other => {}
        }
        out
    }

    fn sample_intel(&mut self, driver: &Driver, now: Instant, out: &mut CpuPower) {
        // Units: read once, since 0x606 is a static hardware constant.
        if !self.units_ok {
            let Some(unit_msr) = driver.read_msr(MSR_RAPL_POWER_UNIT) else {
                return;
            };
            let (pu, eu) = rapl_units(unit_msr);
            if !(eu > 0.0 && eu.is_finite() && pu > 0.0 && pu.is_finite()) {
                return;
            }
            self.energy_unit_j = Some(eu);
            self.power_unit_w = Some(pu);
            self.units_ok = true;
        }
        let Some(eu) = self.energy_unit_j else { return };
        let Some(pu) = self.power_unit_w else { return };

        // PL1/PL2/TDP are firmware constants, but a single transient MSR read
        // failure must not cache None permanently: retry on each sample until
        // both limit MSRs answer, even if one of them is legitimately None.
        // A failed read only skips this refresh — the energy counters below
        // still run, so one dead limits register cannot discard a live
        // measurement for the sample.
        {
            if let Some(limit) = driver.read_msr(MSR_PKG_POWER_LIMIT) {
                if let Some(info) = driver.read_msr(MSR_PKG_POWER_INFO) {
                    let (tdp, pl1, pl2) = pkg_power_limits(limit, info, pu);
                    self.tdp_w = tdp;
                    self.pl1_w = pl1;
                    self.pl2_w = pl2;
                }
            }
        }

        // Package and core-rail counters are real measurements — reported even
        // when they read 0 (a halted CPU genuinely draws ~0). Keep each raw
        // read in a local so the source check below does not re-read the MSRs.
        let pkg_raw = driver.read_msr(MSR_PKG_ENERGY_STATUS);
        out.package_w = domain_power(
            &mut self.pkg,
            pkg_raw.map(|v| v as u32),
            now,
            eu,
            false,
        );
        let pp0_raw = driver.read_msr(MSR_PP0_ENERGY_STATUS);
        out.cores_w = domain_power(
            &mut self.pp0,
            pp0_raw.map(|v| v as u32),
            now,
            eu,
            false,
        );
        // DRAM and graphics planes are optional hardware: consumer desktops
        // often have neither (no iGPU, board without the DRAM plane) and the
        // register answers 0 forever — retired to None after two zero deltas.
        let dram_raw = driver.read_msr(MSR_DRAM_ENERGY_STATUS);
        out.dram_w = domain_power(
            &mut self.dram,
            dram_raw.map(|v| v as u32),
            now,
            eu,
            true,
        );
        let pp1_raw = driver.read_msr(MSR_PP1_ENERGY_STATUS);
        out.graphics_w = domain_power(
            &mut self.pp1,
            pp1_raw.map(|v| v as u32),
            now,
            eu,
            true,
        );
        out.tdp_w = self.tdp_w;
        out.pl1_w = self.pl1_w;
        out.pl2_w = self.pl2_w;
        // Only claim the Intel RAPL source when at least one energy domain
        // actually answered a read this sample. Otherwise the driver/MSR path
        // is dead (PawnIO module missing, VM, locked CPU) and reporting
        // `IntelRapl` with all-None fields would make the UI claim a working
        // measurement that does not exist.
        if pkg_raw.is_some()
            || pp0_raw.is_some()
            || dram_raw.is_some()
            || pp1_raw.is_some()
        {
            out.source = PowerSource::IntelRapl;
        }
    }

    fn sample_amd(&mut self, driver: &Driver, now: Instant, out: &mut CpuPower) {
        if self.energy_unit_j.is_none() {
            let Some(unit_msr) = driver.read_msr(AMD_MSR_RAPL_POWER_UNIT) else {
                return;
            };
            let eu = amd_energy_unit(unit_msr);
            if !(eu > 0.0 && eu.is_finite()) {
                return;
            }
            self.energy_unit_j = Some(eu);
        }
        let Some(eu) = self.energy_unit_j else { return };

        // One read feeds both the differencing and the source check below:
        // re-reading the register for the source check could answer
        // differently and advertise `AmdRapl` next to all-None fields (or the
        // reverse) — the Intel path keeps its reads in locals for the same
        // reason.
        let pkg_raw = driver.read_msr(AMD_MSR_PKG_ENERGY_STATUS);
        out.package_w = domain_power(&mut self.pkg, pkg_raw.map(|v| v as u32), now, eu, false);
        // NOT reading AMD_MSR_CORE_ENERGY_STATUS (0xC001029A): per-core counter
        // (turbostat `has_per_core_rapl` — "AMD specific"). One unpinned read
        // yields one arbitrary core's energy, and presenting that as the
        // package's core draw would be a 10x understatement on an 8-core part.
        // Summing it needs a per-core affinity sweep like cpu.rs's temperature
        // walk — deliberately out of scope here.
        out.cores_w = None;
        // TDP / PL1 / PL2: no verified MSR home on Zen — the PPT limit lives in
        // the SMU behind SMN/HSMP accesses, not in an architectural MSR
        // (neither the kernel msr-index.h nor Amd17Cpu.cs reads one). None
        // rather than a guess.
        out.tdp_w = None;
        out.pl1_w = None;
        out.pl2_w = None;
        // As on Intel: only advertise the RAPL source if the energy counter
        // actually answered this sample.
        if pkg_raw.is_some() {
            out.source = PowerSource::AmdRapl;
        }
    }
}

// ---------------------------------------------------------------------------
// Whole-platform estimate (pure, tested)
// ---------------------------------------------------------------------------

/// RAM generation for the per-module draw estimate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RamGen {
    Ddr4,
    Ddr5,
    #[default]
    Unknown,
}

/// Everything the estimate needs; measured values are real when available and
/// 0 when not. Untrusted config data — every float is sanitized.
#[derive(Clone, Debug, Default)]
pub struct EstimateInputs {
    /// Installed module count when known (SMBIOS); None → capacity fallback.
    pub dimm_count: Option<u32>,
    pub ram_gb: f32,
    pub ram_gen: RamGen,
    /// Built-in drives (SSD/HDD/NVMe) count.
    pub drive_count: u32,
    /// Per-drive rated maximum in W (from Identify device data), when known.
    pub drive_rated_max_w: Vec<f32>,
    pub fan_count: u32,
    /// Measured CPU package draw (0 = not measured).
    pub cpu_package_w: f32,
    /// Measured GPU draw (0 = not measured).
    pub gpu_w: f32,
    pub has_discrete_gpu: bool,
    pub is_laptop: bool,
}

/// One line per platform part plus the totals: DC sum, the measured subset,
/// and the estimated wall draw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlatformEstimate {
    /// (part name in Chinese, W) — CPU/显卡 are the measured values when
    /// available, the other parts are estimates.
    pub parts: Vec<(String, f32)>,
    /// Sum of actually measured parts (CPU package + GPU).
    pub measured_w: f32,
    /// Estimated total DC draw.
    pub estimated_w: f32,
    /// Estimated AC draw at the wall = estimated_w / 0.9. ESTIMATE — a real
    /// wall meter is the only honest source for this number.
    pub wall_w: f32,
}

// Canonical part keys for `PlatformEstimate::parts`. Kept language-neutral
// (the UI translates them at display time) so comparisons stay stable when
// the UI language switches.
pub const PART_CPU: &str = "CPU";
pub const PART_GPU: &str = "显卡";
pub const PART_RAM: &str = "内存";
pub const PART_DRIVE: &str = "硬盘";
pub const PART_BOARD: &str = "主板";
pub const PART_FANS: &str = "风扇";

// Coefficients — conservative, industry-common magnitudes; each cites its
// basis. No real part here reaches the saturation ceiling; the caps exist so
// absurd/NaN config values cannot poison the sum.
//
/// DDR4 module: ~1.5-3 W per module (JEDEC-level, idle-light); 3 W = the
/// conservative end. DDR5 modules run ~1 W hotter per module at the same
/// class; 4 W.
const DDR4_W_PER_DIMM: f32 = 3.0;
const DDR5_W_PER_DIMM: f32 = 4.0;
/// Unknown generation: mid-point of the two above.
const UNKNOWN_W_PER_DIMM: f32 = 3.5;
/// Capacity fallbacks when the DIMM count is unknown: DDR4 modules are
/// typically 8 GB, DDR5 modules 16 GB.
const DDR4_GB_PER_DIMM: f32 = 8.0;
const DDR5_GB_PER_DIMM: f32 = 16.0;
const UNKNOWN_GB_PER_DIMM: f32 = 16.0;
/// Unrated drive: typical rated draw between a SATA SSD (~2-3 W) and a 7200
/// rpm HDD (~5-8 W).
const DRIVE_W_UNRATED: f32 = 3.0;
/// NVMe rated-draw cap: the PCIe/NVMe power envelope is 8 W (the same cap the
/// PS5 storage rule enforces); rated values above it are clamped.
const DRIVE_W_MAX: f32 = 8.0;
/// Board overhead (PCH, VRM losses, fan/USB/RGB headers): ~15 W desktop,
/// ~6 W laptop (the SoC absorbs most of it there).
const BOARD_W_DESKTOP: f32 = 15.0;
const BOARD_W_LAPTOP: f32 = 6.0;
/// One PWM fan at nominal voltage: 12 V × 0.05-0.2 A → 0.6-2.4 W; 1.5 W mid.
const FAN_W: f32 = 1.5;
/// Idle draw of a desktop dGPU when no measurement exists (an RTX 3070 idles
/// around 10-15 W; 15 W is the conservative middle). Laptop dGPUs idle lower.
const DGPU_IDLE_W_DESKTOP: f32 = 15.0;
const DGPU_IDLE_W_LAPTOP: f32 = 6.0;
/// PSU conversion efficiency at typical load (80Plus Gold class) — wall draw
/// = DC total / 0.9. Marked as an estimate everywhere it is displayed.
const PSU_EFFICIENCY: f32 = 0.9;
/// Saturation ceiling per part: nothing real comes near it; it keeps NaN/inf
/// inputs from poisoning the sum.
const PART_SATURATE_W: f32 = 65535.0;
const MAX_DIMMS: f32 = 32.0;
const MAX_DRIVES: usize = 32;
const MAX_FANS: u32 = 64;

/// Price every platform part and total it up. Pure: same inputs → same output,
/// monotonic in every numeric input, finite under any input.
pub fn estimate_platform(inputs: &EstimateInputs) -> PlatformEstimate {
    // Sanitize: config/SMBIOS numbers are untrusted — non-finite or negative
    // means "not measured" (0), everything else saturates at the ceiling.
    let sane = |v: f32| -> f32 {
        if v.is_finite() && v > 0.0 {
            v.min(PART_SATURATE_W)
        } else {
            0.0
        }
    };

    let cpu = sane(inputs.cpu_package_w);
    let gpu_measured = sane(inputs.gpu_w);
    let measured_w = cpu + gpu_measured;

    // GPU: measured when available; otherwise an idle draw estimate — but only
    // when a dGPU is actually present. iGPU draw is inside the CPU package
    // measurement already, so no dGPU means 0 here.
    let gpu = if gpu_measured > 0.0 {
        gpu_measured
    } else if inputs.has_discrete_gpu {
        if inputs.is_laptop {
            DGPU_IDLE_W_LAPTOP
        } else {
            DGPU_IDLE_W_DESKTOP
        }
    } else {
        0.0
    };

    let (per_dimm, gb_per_dimm) = match inputs.ram_gen {
        RamGen::Ddr4 => (DDR4_W_PER_DIMM, DDR4_GB_PER_DIMM),
        RamGen::Ddr5 => (DDR5_W_PER_DIMM, DDR5_GB_PER_DIMM),
        RamGen::Unknown => (UNKNOWN_W_PER_DIMM, UNKNOWN_GB_PER_DIMM),
    };
    let ram = match inputs.dimm_count {
        Some(n) if n > 0 => n.min(MAX_DIMMS as u32) as f32 * per_dimm,
        // Capacity fallback: DIMM count unknown (SMBIOS absent) — assume the
        // typical module size for the generation, at least one module when
        // any capacity is reported at all.
        _ => {
            let dimms = (sane(inputs.ram_gb) / gb_per_dimm).ceil().min(MAX_DIMMS);
            dimms * per_dimm
        }
    };

    // Drives: rated maximum per drive, clamped to the NVMe envelope; drives
    // without a rating take the typical value. Ratings beyond drive_count
    // still count (monotonic in both inputs).
    let drives = (inputs.drive_count as usize)
        .min(MAX_DRIVES)
        .max(inputs.drive_rated_max_w.len().min(MAX_DRIVES));
    let mut drive_w = 0.0;
    for i in 0..drives {
        let rated = inputs
            .drive_rated_max_w
            .get(i)
            .map(|w| sane(*w))
            .unwrap_or(DRIVE_W_UNRATED);
        drive_w += rated.min(DRIVE_W_MAX);
    }

    let fans = inputs.fan_count.min(MAX_FANS) as f32 * FAN_W;
    let board = if inputs.is_laptop {
        BOARD_W_LAPTOP
    } else {
        BOARD_W_DESKTOP
    };

    let parts = vec![
        (PART_CPU.to_string(), cpu),
        (PART_GPU.to_string(), gpu),
        (PART_RAM.to_string(), ram),
        (PART_DRIVE.to_string(), drive_w),
        (PART_BOARD.to_string(), board),
        (PART_FANS.to_string(), fans),
    ];
    let estimated_w: f32 = parts.iter().map(|(_, w)| *w).sum();
    let wall_w = estimated_w / PSU_EFFICIENCY;
    PlatformEstimate {
        parts,
        measured_w,
        estimated_w,
        wall_w,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// A realistic 0x606 reading: power unit 2^-3 W, energy unit 2^-14 J,
    /// time unit 2^-10 s → 0x000A_0E03. Both units must decode exactly.
    #[test]
    fn rapl_units_decode_kernel_layout() {
        let msr = (0xAu64 << 16) | (0x0E << 8) | 0x3;
        let (pu, eu) = rapl_units(msr);
        assert_eq!(pu, 0.125);
        assert_eq!(eu, 1.0 / 16384.0);
        // all-zero register (a CPU without the MSR faked by a driver) must not
        // produce a division-by-zero-prone unit
        let (pu0, eu0) = rapl_units(0);
        assert_eq!(pu0, 1.0);
        assert_eq!(eu0, 1.0);
    }

    /// PL1/PL2/TDP bit fields against synthetic MSR values with power unit
    /// 0.125 W — mirrors the kernel's primitive table (PL1 bits 14:0 @ enable
    /// 15, PL2 bits 46:32 @ enable 47, thermal spec 0x614 bits 14:0).
    #[test]
    fn pkg_power_limits_decode_with_enable_bits() {
        let pu = 0.125f32;
        // PL1 = 240 W → raw 1920; PL2 = 300 W → raw 2400; TDP = 125 W → 1000.
        let limit = 1920u64 | (1 << 15) | (2400u64 << 32) | (1u64 << 47);
        let info = 1000u64 | (800u64 << 16) | (4096u64 << 32);
        let (tdp, pl1, pl2) = pkg_power_limits(limit, info, pu);
        assert_eq!(tdp, Some(125.0));
        assert_eq!(pl1, Some(240.0));
        assert_eq!(pl2, Some(300.0));

        // enable bits clear → None even with values present
        let (tdp, pl1, pl2) = pkg_power_limits(1920 | (2400u64 << 32), info, pu);
        assert_eq!(tdp, Some(125.0));
        assert_eq!(pl1, None);
        assert_eq!(pl2, None);

        // zero raw value never surfaces as a "0 W limit"
        let (_, pl1, _) = pkg_power_limits(1 << 15, info, pu);
        assert_eq!(pl1, None);
    }

    #[test]
    fn counter_energy_first_sample_has_no_baseline() {
        let mut prev = None;
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(counter_energy(&mut prev, Some(1000), t1, 1.0), None);
        // baseline is now set: +1000 units over the next second → 1000 W
        assert_eq!(counter_energy(&mut prev, Some(2000), t1 + Duration::from_secs(1), 1.0), Some(1000.0));
    }

    #[test]
    fn counter_energy_wraps_modulo_2_32() {
        // both instants derive from one t0 so the interval is exactly 1 s and
        // the wattage is exactly representable in f32
        let t0 = Instant::now();
        let mut prev = Some((0xFFFF_FF00u32, t0));
        // 0x3F - 0xFFFFFF00 (mod 2^32) = 0x13F = 319 units over 1 s
        assert_eq!(counter_energy(&mut prev, Some(0x0000_003F), t0 + Duration::from_secs(1), 1.0), Some(319.0));
    }

    #[test]
    fn counter_energy_skips_short_intervals_and_keeps_baseline() {
        let mut prev = Some((0u32, Instant::now()));
        let t0 = prev.unwrap().1;
        // 150 ms — below the 200 ms gate: None, baseline untouched
        assert_eq!(counter_energy(&mut prev, Some(100), t0 + Duration::from_millis(150), 1.0), None);
        // the next (1 s) sample diffs the FULL span: 100 units over 1 s
        assert_eq!(counter_energy(&mut prev, Some(100), t0 + Duration::from_secs(1), 1.0), Some(100.0));
    }

    #[test]
    fn counter_energy_rejects_implausible_power_but_rebaselines() {
        let mut prev = Some((0u32, Instant::now()));
        let t0 = prev.unwrap().1;
        // 3000 units over 1 s = 3000 W → rejected
        assert_eq!(counter_energy(&mut prev, Some(3000), t0 + Duration::from_secs(1), 1.0), None);
        // baseline advanced to 3000: the next delta is computed from there
        assert_eq!(counter_energy(&mut prev, Some(3100), t0 + Duration::from_secs(2), 1.0), Some(100.0));
    }

    #[test]
    fn counter_energy_rebaselines_when_clock_steps_back() {
        let t0 = Instant::now();
        // baseline sits "in the future" relative to the sample time
        let mut prev = Some((100u32, t0 + Duration::from_secs(10)));
        assert_eq!(counter_energy(&mut prev, Some(200), t0, 1.0), None);
        // baseline advanced to (200, t0): the next sample works normally
        assert_eq!(counter_energy(&mut prev, Some(300), t0 + Duration::from_secs(1), 1.0), Some(100.0));
    }

    /// After suspend/resume the wall clock can jump far beyond a 32-bit
    /// counter's unambiguous wrap period; wrapping_sub could then report a
    /// fabricated power spike. Re-baseline instead.
    #[test]
    fn counter_energy_rebaselines_after_a_long_gap() {
        let t0 = Instant::now();
        let unit_j = 1.0;
        let mut prev = Some((0xFFFF_FF00u32, t0));
        let t1 = t0 + max_counter_interval(unit_j) + Duration::from_millis(1000);
        assert_eq!(counter_energy(&mut prev, Some(0x3F), t1, unit_j), None);
        assert_eq!(prev, Some((0x3F, t1)));
        let t2 = t1 + Duration::from_millis(1000);
        assert_eq!(counter_energy(&mut prev, Some(0x3F + 1000), t2, unit_j), Some(1000.0));
    }

    /// The 2^-16 J unit (Zen, newer Intel) reaches full scale at 65 536 J —
    /// ~33 s at the plausibility ceiling. A cap derived from Intel's 61 µJ
    /// unit (~131 s) would let a busy interval wrap several times and alias
    /// to a small, plausible-looking wattage; with the per-unit cap the same
    /// gap re-baselines instead.
    #[test]
    fn counter_energy_small_unit_caps_before_the_second_wrap() {
        let unit_j = 2f32.powi(-16);
        assert_eq!(
            max_counter_interval(unit_j),
            Duration::from_secs_f64(65_536.0 / MAX_VALID_W as f64)
        );
        let t0 = Instant::now();
        let mut prev = Some((0xFFFF_FF00u32, t0));
        let t1 = t0 + max_counter_interval(unit_j) + Duration::from_millis(1000);
        assert_eq!(counter_energy(&mut prev, Some(0x3F), t1, unit_j), None);
        assert_eq!(prev, Some((0x3F, t1)));
        // sanity on the other side: Intel's 61 µJ unit still spans ~131 s
        assert_eq!(
            max_counter_interval(1.0 / 16384.0),
            Duration::from_secs_f64((u32::MAX as f64 + 1.0) / 16384.0 / MAX_VALID_W as f64)
        );
    }

    #[test]
    fn counter_energy_missing_read_keeps_baseline() {
        let mut prev = Some((100u32, Instant::now()));
        let t0 = prev.unwrap().1;
        // register read failed (None) — baseline must survive
        assert_eq!(counter_energy(&mut prev, None, t0 + Duration::from_secs(1), 1.0), None);
        // the surviving baseline means the next accepted sample diffs the FULL
        // two seconds: 100 units over 2 s = 50 W (a clobbered baseline would
        // have produced something else entirely)
        assert_eq!(counter_energy(&mut prev, Some(200), t0 + Duration::from_secs(2), 1.0), Some(50.0));
    }

    #[test]
    fn optional_domain_retires_after_two_zero_deltas() {
        let mut st = DomainState::new();
        let t0 = Instant::now();
        // a DRAM plane that answers 0 forever: the first sample only sets the
        // baseline (None); the first zero delta still reports 0 W (could be a
        // genuine idle), and the SECOND zero delta is the moment the domain is
        // concluded absent — that call already answers None…
        assert_eq!(domain_power(&mut st, Some(0), t0 + Duration::from_secs(1), 1.0, true), None);
        assert_eq!(domain_power(&mut st, Some(0), t0 + Duration::from_secs(2), 1.0, true), Some(0.0));
        assert_eq!(domain_power(&mut st, Some(0), t0 + Duration::from_secs(3), 1.0, true), None);
        // …and stays None permanently
        assert_eq!(domain_power(&mut st, Some(0), t0 + Duration::from_secs(4), 1.0, true), None);
        assert_eq!(domain_power(&mut st, Some(0), t0 + Duration::from_secs(5), 1.0, true), None);

        // a live domain never retires: non-zero deltas keep resetting the probe
        let mut live = DomainState::new();
        assert_eq!(domain_power(&mut live, Some(0), t0 + Duration::from_secs(1), 1.0, true), None);
        assert_eq!(domain_power(&mut live, Some(610), t0 + Duration::from_secs(2), 1.0, true), Some(610.0));
        assert_eq!(domain_power(&mut live, Some(610), t0 + Duration::from_secs(3), 1.0, true), Some(0.0));
        assert_eq!(domain_power(&mut live, Some(1220), t0 + Duration::from_secs(4), 1.0, true), Some(610.0));

        // non-retiring domains (package/cores) always report, even all-zero
        let mut pkg = DomainState::new();
        assert_eq!(domain_power(&mut pkg, Some(0), t0 + Duration::from_secs(1), 1.0, false), None);
        assert_eq!(domain_power(&mut pkg, Some(0), t0 + Duration::from_secs(2), 1.0, false), Some(0.0));
        assert_eq!(domain_power(&mut pkg, Some(0), t0 + Duration::from_secs(3), 1.0, false), Some(0.0));
    }

    #[test]
    fn estimate_platform_empty_inputs_is_board_only() {
        let out = estimate_platform(&EstimateInputs::default());
        // desktop board overhead is the only thing left standing
        assert_eq!(out.estimated_w, BOARD_W_DESKTOP);
        assert_eq!(out.measured_w, 0.0);
        assert!((out.wall_w - BOARD_W_DESKTOP / PSU_EFFICIENCY).abs() < 1e-4);
        assert_eq!(out.parts.len(), 6);
        assert!(out.parts.iter().all(|(name, w)| !name.is_empty() && w.is_finite()));
    }

    /// Monotonicity: raising any numeric input must never lower the total.
    /// (ram_gen/is_laptop are categorical, not ordered — excluded on purpose.)
    #[test]
    fn estimate_platform_is_monotonic() {
        let base = EstimateInputs {
            dimm_count: Some(2),
            ram_gb: 32.0,
            ram_gen: RamGen::Ddr5,
            drive_count: 2,
            drive_rated_max_w: vec![8.0, 3.0],
            fan_count: 3,
            cpu_package_w: 50.0,
            gpu_w: 60.0,
            has_discrete_gpu: true,
            is_laptop: false,
        };
        let total = |i: &EstimateInputs| estimate_platform(i).estimated_w;
        let base_total = total(&base);

        let mut bigger = base.clone();
        bigger.dimm_count = Some(4);
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.ram_gb = 64.0; // only matters when dimm_count is None
        bigger.dimm_count = None;
        let t_none = total(&bigger);
        bigger.ram_gb = 128.0;
        assert!(total(&bigger) >= t_none);

        let mut bigger = base.clone();
        bigger.drive_count = 3;
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.drive_rated_max_w = vec![8.0, 3.0, 8.0];
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.fan_count = 6;
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.cpu_package_w = 120.0;
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.gpu_w = 200.0;
        assert!(total(&bigger) >= base_total);

        let mut bigger = base.clone();
        bigger.has_discrete_gpu = false;
        bigger.gpu_w = 0.0;
        assert!(total(&bigger) <= base_total); // removing a GPU lowers it
    }

    /// Per-generation coefficients and the no-DIMM-count capacity fallback.
    #[test]
    fn estimate_platform_ram_coefficients() {
        let mut inputs = EstimateInputs {
            dimm_count: Some(2),
            ram_gen: RamGen::Ddr4,
            ..Default::default()
        };
        assert_eq!(estimate_platform(&inputs).parts[2].1, 2.0 * DDR4_W_PER_DIMM);
        inputs.ram_gen = RamGen::Ddr5;
        assert_eq!(estimate_platform(&inputs).parts[2].1, 2.0 * DDR5_W_PER_DIMM);

        // unknown count → capacity fallback: 32 GB DDR5 at 16 GB/module = 2
        inputs.dimm_count = None;
        inputs.ram_gb = 32.0;
        inputs.ram_gen = RamGen::Ddr5;
        assert_eq!(estimate_platform(&inputs).parts[2].1, 2.0 * DDR5_W_PER_DIMM);
        // 12 GB rounds up to a single module
        inputs.ram_gb = 12.0;
        assert_eq!(estimate_platform(&inputs).parts[2].1, DDR5_W_PER_DIMM);
        // zero capacity → zero RAM draw
        inputs.ram_gb = 0.0;
        assert_eq!(estimate_platform(&inputs).parts[2].1, 0.0);
    }

    /// Absurd, NaN/inf and negative inputs must produce a finite, sane result
    /// — never NaN/inf, never a panic.
    #[test]
    fn estimate_platform_stays_finite_on_absurd_inputs() {
        let inputs = EstimateInputs {
            dimm_count: Some(u32::MAX),
            ram_gb: f32::NAN,
            ram_gen: RamGen::Ddr5,
            drive_count: u32::MAX,
            drive_rated_max_w: vec![f32::INFINITY, f32::NAN, -5.0, f32::MAX],
            fan_count: u32::MAX,
            cpu_package_w: f32::NEG_INFINITY,
            gpu_w: f32::NAN,
            has_discrete_gpu: true,
            is_laptop: false,
        };
        let out = estimate_platform(&inputs);
        assert!(out.estimated_w.is_finite());
        assert!(out.wall_w.is_finite());
        assert!(out.measured_w.is_finite());
        assert!(out.parts.iter().all(|(_, w)| w.is_finite() && *w >= 0.0));
        // caps engaged: 32 DIMMs, 32 drives, 64 fans (parts order:
        // CPU/显卡/内存/硬盘/主板/风扇)
        assert_eq!(out.parts[2].1, MAX_DIMMS * DDR5_W_PER_DIMM);
        assert_eq!(out.parts[5].1, MAX_FANS as f32 * FAN_W);
    }

    /// The laptop switch moves the board coefficient down and the unmeasured
    /// dGPU idle estimate with it.
    #[test]
    fn estimate_platform_laptop_uses_lower_board_and_gpu_idle() {
        let mut inputs = EstimateInputs {
            has_discrete_gpu: true,
            ..Default::default()
        };
        assert_eq!(estimate_platform(&inputs).parts[1].1, DGPU_IDLE_W_DESKTOP);
        inputs.is_laptop = true;
        let out = estimate_platform(&inputs);
        assert_eq!(out.parts[1].1, DGPU_IDLE_W_LAPTOP);
        assert_eq!(out.parts[4].1, BOARD_W_LAPTOP);
    }

    /// On any x86_64 machine the sampler must identify something: a non-empty
    /// brand string, and is_supported agreeing with the CPUID-derived family.
    #[test]
    #[cfg(target_arch = "x86_64")]
    fn sampler_identity_is_sane() {
        let s = CpuPowerSampler::new();
        assert!(!s.cpu_name().is_empty());
        let supported = match s.vendor {
            Vendor::Intel => s.family == 6,
            Vendor::Amd => s.family >= 0x17,
            Vendor::Other => false,
        };
        assert_eq!(s.is_supported(), supported);
        assert!(crate::cpu::cpu_family() > 0);
    }
}
