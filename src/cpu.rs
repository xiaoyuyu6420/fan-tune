//! Portions derived from LibreHardwareMonitor (MPL-2.0) — see NOTICE.md.
//! CPU temperature, per vendor:
//!
//! * **Intel**: per-logical-processor via IA32_THERM_STATUS (MSR 0x19C). The
//!   MSR's digital readout is per-core, so the thread must run on the core it
//!   wants to sample; cores are visited through `SetThreadGroupAffinity`,
//!   which — unlike a plain affinity mask — also reaches processors beyond
//!   the first 64 (processor groups beyond group 0).
//! * **AMD Zen (family 17h and newer)**: one package reading from SMN
//!   `THM_TCON_CUR_TMP` through [`Driver::read_amd_smn`]. The register is
//!   package-wide, so there is nothing per-core to visit; the reported value
//!   is Tctl — exactly what the on-die fan controller and the BIOS curve
//!   react to, which is the number a fan program wants. Per-model Tdie
//!   corrections (1600X/1700X/1800X −20 °C, TR 19xx/29xx −27 °C, 2700X
//!   −10 °C, LibreHardwareMonitor Amd17Cpu.cs, table from Linux k10temp) are
//!   deliberately not applied: they only matter for *displaying* Tdie on
//!   those exact models, while Tctl stays the correct fan-driving signal.
//!
//! **The AMD path is ported from LibreHardwareMonitor's `Amd17Cpu.cs` and
//! PawnIO's `AMDFamily17` module, but it has NOT been verified on real AMD
//! hardware** — treat its first live reading as the verification step.
//!
//! A backend that cannot reach the required registers answers an empty list;
//! no partial read is ever reported as a temperature.

use std::ffi::c_void;

use crate::driver::Driver;

const MSR_IA32_THERM_STATUS: u32 = 0x19C;
const MSR_IA32_TEMPERATURE_TARGET: u32 = 0x1A2;
/// Fallback when IA32_TEMPERATURE_TARGET is unreadable or reports 0.
const TJMAX_FALLBACK: f32 = 100.0;
/// Sanity ceiling for the TjMax byte (bits 16-23 of 0x1A2). Real silicon
/// stays at or below ~110 °C; a garbage read of 0xFF (255) would push every
/// `tjmax - readout` past the 0..=125 window in `read_therm` and silently
/// drop ALL core temperatures — out of window means fall back, not fail.
const TJMAX_MAX_C: f32 = 150.0;

/// AMD Zen (family 17h+): SMN address of `THM_TCON_CUR_TMP`, the current
/// temperature register of the thermalmonitor — the same constant
/// LibreHardwareMonitor's Amd17Cpu.cs reads (`F17H_M01H_THM_TCON_CUR_TMP`).
const F17H_M01H_THM_TCON_CUR_TMP: u32 = 0x0005_9800;
/// CUR_TEMP flags (Amd17Cpu.cs): `RANGE_SEL` [19] and `TJ_SEL` [17:16] signal
/// that the raw value needs the −49 °C offset on newer parts.
const F17H_TEMP_RANGE_SEL_MASK: u32 = 0x8_0000;
const F17H_TEMP_TJ_SEL_MASK: u32 = 0x3_0000;

// ---------- CPU identity (CPUID) ----------

/// `true` on AuthenticAMD CPUs. CPUID leaf 0 is answered by every x86 CPU
/// since the original Pentium; the three 32-bit halves concatenate (EBX, EDX,
/// ECX) into the 12-char vendor string.
#[cfg(target_arch = "x86_64")]
pub fn cpu_vendor_is_amd() -> bool {
    // __cpuid is a plain CPUID wrapper: it cannot cause UB on any input
    let r = std::arch::x86_64::__cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&r.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&r.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&r.ecx.to_le_bytes());
    &vendor == b"AuthenticAMD"
}

#[cfg(not(target_arch = "x86_64"))]
pub fn cpu_vendor_is_amd() -> bool {
    false
}

/// Display family (CPUID leaf 1 EAX): base family [11:8] plus extended family
/// [27:20] shifted — the number that is 0x17 on Zen/Zen+/Zen2, 0x19 on
/// Zen 3/4 and 0x1A on Zen 5. The AMD SMN path here is for these and newer.
#[cfg(target_arch = "x86_64")]
pub fn cpu_family() -> u32 {
    let r = std::arch::x86_64::__cpuid(1);
    ((r.eax >> 8) & 0xF) + (((r.eax >> 20) & 0xFF) << 4)
}

#[cfg(not(target_arch = "x86_64"))]
pub fn cpu_family() -> u32 {
    0
}

// ---------- entry point ----------

/// One temperature reading per logical processor (Intel) or one package
/// reading (AMD): `[("LP0", 47.0), ...]` / `[("Tctl", 62.0), ...]`.
pub fn read_core_temps(driver: &Driver) -> Vec<(String, f32)> {
    if cpu_vendor_is_amd() && cpu_family() >= 0x17 {
        return read_amd_package_temp(driver);
    }
    read_intel_core_temps(driver)
}

// ---------- AMD Zen ----------

/// Decode `THM_TCON_CUR_TMP` into °C: `CUR_TEMP` [31:21] in 0.125 °C steps
/// (`(raw >> 21) * 125 * 0.001`), minus 49 when the range/TJ select bits say
/// so (Amd17Cpu.cs; same decode as Linux k10temp).
fn decode_amd_tctl(raw: u32) -> f32 {
    let mut t = ((raw >> 21) * 125) as f32 * 0.001;
    if raw & F17H_TEMP_RANGE_SEL_MASK != 0 || raw & F17H_TEMP_TJ_SEL_MASK == F17H_TEMP_TJ_SEL_MASK {
        t += -49.0;
    }
    t
}

/// AMD Zen package temperature via SMN. Ported per Amd17Cpu.cs, unverified on
/// AMD silicon. A backend without SMN access (PawnIO without AMDFamily17.bin,
/// or a refused PCI path) returns an empty list — and a decoded value outside
/// 0..150 °C is dropped too: an SMN round trip that silently reads 0 (fabric
/// not up, wrong chipset) must not surface as a believable icy 0 °C, for the
/// same reason the SuperIO dead-reads are filtered.
fn read_amd_package_temp(driver: &Driver) -> Vec<(String, f32)> {
    let Some(raw) = driver.read_amd_smn(F17H_M01H_THM_TCON_CUR_TMP) else {
        return Vec::new();
    };
    let t = decode_amd_tctl(raw);
    if (0.0..=150.0).contains(&t) {
        vec![("Tctl".to_string(), t)]
    } else {
        Vec::new()
    }
}

// ---------- Intel ----------

/// GROUP_AFFINITY (winnt.h): a 64-bit mask plus the group it belongs to. A
/// plain `SetThreadAffinityMask` cannot address processors outside the
/// caller's own group, which capped this poller at 64 logical CPUs.
#[repr(C)]
struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> *mut c_void;
    fn GetActiveProcessorGroupCount() -> u16;
    fn GetActiveProcessorCount(group: u16) -> u32;
    /// Returns nonzero on success; `previous` receives the old affinity.
    fn SetThreadGroupAffinity(
        thread: *mut c_void,
        affinity: *const GroupAffinity,
        previous: *mut GroupAffinity,
    ) -> i32;
}

/// One temperature per logical processor across ALL processor groups.
/// IA32_TEMPERATURE_TARGET (MSR 0x1A2, bits 16-23) is read on each core
/// while the thread is pinned there: on Intel hybrid (P-core/E-core) parts
/// Tjmax can differ between core types, so a single package-level value
/// would misstate the temperature of every core of the other type. Cores
/// whose affinity pin or MSR read fails are skipped silently — no partial
/// read is reported as an error.
fn read_intel_core_temps(driver: &Driver) -> Vec<(String, f32)> {
    let groups = unsafe { GetActiveProcessorGroupCount() }.max(1);
    let thread = unsafe { GetCurrentThread() };
    let mut out = Vec::new();
    // global LP counter for the labels: numbering follows the attempted
    // order, so a skipped core leaves a gap exactly like it did before the
    // multi-group support (names stay stable for a given topology)
    let mut lp = 0usize;
    for group in 0..groups {
        // a processor group holds at most 64 logical processors by ABI
        let count = (unsafe { GetActiveProcessorCount(group) } as usize).min(64);
        for i in 0..count {
            let target = GroupAffinity {
                mask: 1usize << i,
                group,
                reserved: [0; 3],
            };
            let mut previous = GroupAffinity {
                mask: 0,
                group: 0,
                reserved: [0; 3],
            };
            let pinned =
                unsafe { SetThreadGroupAffinity(thread, &target, &mut previous) } != 0;
            if !pinned {
                lp += 1;
                continue; // core outside this process's affinity — skip it
            }
            // Read both MSRs while pinned to this logical processor: 0x1A2
            // and 0x19C are per-core on hybrid Intel parts.
            let tjmax = driver
                .read_msr(MSR_IA32_TEMPERATURE_TARGET)
                .map(|m| ((m >> 16) & 0xFF) as f32)
                // out-of-window byte (0, or garbage ≥ TJMAX_MAX_C) → the
                // fallback, never a Tjmax that discards every core temp
                .filter(|v| *v > 0.0 && *v <= TJMAX_MAX_C)
                .unwrap_or(TJMAX_FALLBACK);
            let temp = read_therm(driver, tjmax);
            unsafe { SetThreadGroupAffinity(thread, &previous, std::ptr::null_mut()) };
            if let Some(t) = temp {
                out.push((format!("LP{lp}"), t));
            }
            lp += 1;
        }
    }
    out
}

/// One core's temperature, after validating the readout bits.
fn read_therm(driver: &Driver, tjmax: f32) -> Option<f32> {
    let msr = driver.read_msr(MSR_IA32_THERM_STATUS)?;
    // bit31 = readout valid; a failed transaction already surfaces as None
    // from read_msr, so a zero readout here is a real reading: the field
    // saturates at 0, meaning "at or above Tjmax". Never hide that core.
    if msr & (1 << 31) == 0 {
        return None;
    }
    let readout = ((msr >> 16) & 0x7F) as f32;
    let t = tjmax - readout;
    (0.0..=125.0).contains(&t).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Tctl decode, checked against the reference formula
    /// (`(raw >> 21) * 125 * 0.001` plus the −49 flag) for a realistic
    /// 60 °C part and all three flag encodings.
    #[test]
    fn amd_tctl_decode_matches_the_reference() {
        // 60 °C = 480 * 0.125 °C steps
        assert!((decode_amd_tctl(480 << 21) - 60.0).abs() < 1e-3);
        // RANGE_SEL set: the same silicon value reads 49 °C cooler
        assert!((decode_amd_tctl((480 << 21) | F17H_TEMP_RANGE_SEL_MASK) - 11.0).abs() < 1e-3);
        // TJ_SEL = 0b11 says the same thing on newer parts
        assert!((decode_amd_tctl((480 << 21) | F17H_TEMP_TJ_SEL_MASK) - 11.0).abs() < 1e-3);
        // partial TJ_SEL (0b01/0b10) is NOT the offset marker
        assert!((decode_amd_tctl((480 << 21) | 0x1_0000) - 60.0).abs() < 1e-3);
    }

    /// CPUID sanity on whatever machine runs the tests: family is never 0 on
    /// a real x86 CPU, and the vendor predicate must answer consistently.
    #[test]
    fn cpuid_helpers_answer_sensibly() {
        assert!(cpu_family() > 0);
        // calling twice must not change its mind (no hidden state)
        assert_eq!(cpu_vendor_is_amd(), cpu_vendor_is_amd());
    }
}
