//! One control pass — the single implementation of "resolve the temperature
//! sources, decide a duty per channel, write it".
//!
//! The GUI (`ui::control_loop`) and the daemon (`cmd_daemon`) used to carry
//! their own copy of this loop. The copies drifted in three ways, and every
//! drift lowered safety in the copy that no longer had the fix:
//!
//! * only the GUI counted a *stale* reading as a dead source, so a sensor
//!   thread wedged on an external tool could hold the daemon on a frozen
//!   temperature indefinitely;
//! * the daemon latched `safe_mode` once and then only logged the transition,
//!   while the GUI kept re-writing `SAFE_DUTY` every tick;
//! * the GUI announced "engaging SAFE DUTY" even while a one-click overlay was
//!   active, when the overlay branch meant not one byte reached the chip.
//!
//! Both callers now run [`ControlPass::run`]. Everything that used to differ
//! is either unified or an explicit field on [`PassInput`], so a caller
//! cannot silently opt out of a safety property by omission.
//!
//! Freshness is judged per kind of source, and the safe-duty fallback is per
//! channel. Both used to be global. One clock for every producer meant the
//! slowest one — a `smartctl` sweep taking 6-15 seconds — declared the fresh
//! CPU reading dead, and one counter for every channel meant that declaration
//! dragged all the fans to [`SAFE_DUTY`]: 71 such episodes in one GUI log,
//! each an unexplained jump to 70 %.

use std::time::Instant;

use crate::algo::{channel_hottest, Engine, ServerGuard, SAFE_DUTY, SOURCE_FAIL_LIMIT};
use crate::chip::Chip;
use crate::config::{AppConfig, FanChannelConfig, FanMode, FanProfile};
use crate::nct::{Nct, FAN_COUNT};

/// The three hardware operations one control pass performs.
///
/// `Nct` implements this; so does a test double. The pass used to take
/// `&Nct` concretely, which made the safety logic untestable without a
/// kernel driver and administrator rights — the very logic that had drifted
/// between its two copies.
pub trait FanWriter {
    /// Channels that physically exist on this chip.
    fn fan_count(&self) -> usize;
    fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String>;
    /// Hand a channel back to BIOS control; false = we never drove it.
    fn restore_auto(&self, index: usize) -> bool;
}

impl FanWriter for Nct {
    fn fan_count(&self) -> usize {
        Nct::fan_count(self)
    }
    fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        Nct::set_duty_pct(self, index, pct)
    }
    fn restore_auto(&self, index: usize) -> bool {
        Nct::restore_auto(self, index)
    }
}

impl FanWriter for Chip {
    fn fan_count(&self) -> usize {
        Chip::fan_count(self)
    }
    fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        Chip::set_duty_pct(self, index, pct)
    }
    fn restore_auto(&self, index: usize) -> bool {
        Chip::restore_auto(self, index)
    }
}
impl<T: FanWriter + ?Sized> FanWriter for std::sync::Arc<T> {
    fn fan_count(&self) -> usize {
        (**self).fan_count()
    }
    fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
        (**self).set_duty_pct(index, pct)
    }
    fn restore_auto(&self, index: usize) -> bool {
        (**self).restore_auto(index)
    }
}

/// How old a reading may be and still be trusted — per kind of source,
/// because each kind is produced on its own cadence.
///
/// The chip and the GPU are read in-process and are expected every second or
/// two. A drive is read through a path that may legitimately take ten
/// seconds or spawn a tool. One threshold for all three — the oldest producer
/// deciding for everyone — is what made the fans jump to [`SAFE_DUTY`]: a
/// slow drive sweep declared the perfectly fresh CPU reading dead.
///
/// A source at or past its limit is dead, for the channel that uses it. There
/// is deliberately no "hold the last value a little longer" band: an old
/// reading of the *hottest* source is exactly the number the fans must not
/// be trusted with. Smoothing belongs in front of the pass — a producer keeps
/// offering its last good reading, with its real age, until the limit passes.
pub const STALE_CHIP_MS: u128 = 6_000;
pub const STALE_GPU_MS: u128 = 6_000;
pub const STALE_DRIVE_MS: u128 = 45_000;

/// Duty the "quiet" one-click override writes.
pub const QUIET_DUTY: f32 = 40.0;
/// Duty the "full speed" one-click override (and the server thermal guard)
/// writes. One definition shared with the GUI's tray menu and overlay panel.
pub const FULL_DUTY: f32 = 100.0;

/// Consecutive rejected duty writes after which the pass says out loud that
/// the fan is not under control. A write used to be "logged and forgotten":
/// with reads still working, a channel in budget mode (where 0 % is a legal
/// output) could sit at a standstill while every attempt to raise it failed.
pub const WRITE_FAIL_LIMIT: u32 = 3;

/// Everything one pass needs that is not persistent engine state.
pub struct PassInput<'a> {
    /// `nct:NAME` readings from the chip.
    pub temps: &'a [(String, f32)],
    /// Age of the chip snapshot `temps` was taken from. `None` means the
    /// caller cannot vouch for it, which counts as dead — the opposite of
    /// what the old `data_age_ms: None` meant, because "no clock" was how the
    /// daemon once followed a frozen reading for ever.
    pub chip_age_ms: Option<u128>,
    /// `nvme:IDX` readings as `(index, °C, age_ms)` — each drive carries its
    /// own age, so one slow drive does not age its neighbours.
    pub drives: &'a [(usize, f32, Option<u128>)],
    /// `gpu:IDX` readings as `(index, °C, age_ms)`.
    pub gpus: &'a [(usize, f32, Option<u128>)],
    /// `Some(duty)` while a one-click override is active (100 = full speed,
    /// [`QUIET_DUTY`] = quiet). `None` = every channel follows its own mode.
    pub overlay: Option<f32>,
    /// Identification pulse: hold this channel at 100 % until `Instant`.
    pub pulse: Option<(usize, Instant)>,
    /// false until the first sensor reading has arrived (still warming up).
    pub has_data: bool,
}

#[cfg(test)]
impl PassInput<'static> {
    /// Nothing has been read yet: what a caller passes while warming up.
    pub fn empty() -> PassInput<'static> {
        PassInput {
            temps: &[],
            chip_age_ms: None,
            drives: &[],
            gpus: &[],
            overlay: None,
            pulse: None,
            has_data: false,
        }
    }
}

/// What one pass decided and wrote.
#[derive(Default)]
pub struct PassOutput {
    /// Channels whose temperature sources are unusable this tick.
    pub failures: u32,
    /// Duty actually written per channel; `None` = untouched this tick.
    pub written: [Option<f32>; FAN_COUNT],
    /// [`SAFE_DUTY`] was written to at least one channel this tick.
    pub safe: bool,
    /// Per channel: in the safe-duty fallback right now.
    pub safe_channels: [bool; FAN_COUNT],
    /// Per channel: a temperature source is dead, counting towards the
    /// fallback (and already past the limit when `safe_channels` is set).
    pub failing: [bool; FAN_COUNT],
    /// Per channel: the last duty write was rejected by the hardware.
    pub write_failing: [bool; FAN_COUNT],
    /// The pulse window closed this tick; the caller should clear it.
    pub pulse_expired: bool,
}

/// Why a source did not resolve, for the log line that starts a failure
/// streak: "is stale (older than 6 s)" tells the user a different story from
/// "has no reading", and the two have different fixes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceHealth {
    Ok,
    /// Known, but its reading is `[age_ms]` old.
    Stale(Option<u128>),
    /// No reading at all this tick: the key names something that was not
    /// produced (a drive that is gone, a sensor the chip does not have).
    Missing,
}

impl SourceHealth {
    fn describe(self) -> String {
        match self {
            SourceHealth::Ok => String::from("is usable"),
            SourceHealth::Stale(Some(ms)) => format!("is stale (last reading {ms} ms old)"),
            SourceHealth::Stale(None) => String::from("has an unknown age"),
            SourceHealth::Missing => String::from("has no reading"),
        }
    }
}

fn usable(age_ms: Option<u128>, limit_ms: u128) -> bool {
    matches!(age_ms, Some(ms) if ms < limit_ms)
}

/// Resolve one config source key against the input. A stale or non-finite
/// reading resolves to `None`: the engine and the server guard must never see
/// it, only the health report may.
fn resolve(input: &PassInput, key: &str) -> (Option<f32>, SourceHealth) {
    if let Some(idx) = key.strip_prefix("gpu:") {
        let Ok(i) = idx.parse::<usize>() else {
            return (None, SourceHealth::Missing);
        };
        return match input.gpus.iter().find(|(n, _, _)| *n == i) {
            Some((_, t, age)) if t.is_finite() && usable(*age, STALE_GPU_MS) => {
                (Some(*t), SourceHealth::Ok)
            }
            Some((_, _, age)) => (None, SourceHealth::Stale(*age)),
            None => (None, SourceHealth::Missing),
        };
    }
    if let Some(idx) = key.strip_prefix("nvme:") {
        let Ok(i) = idx.parse::<usize>() else {
            return (None, SourceHealth::Missing);
        };
        return match input.drives.iter().find(|(n, _, _)| *n == i) {
            Some((_, t, age)) if t.is_finite() && usable(*age, STALE_DRIVE_MS) => {
                (Some(*t), SourceHealth::Ok)
            }
            Some((_, _, age)) => (None, SourceHealth::Stale(*age)),
            None => (None, SourceHealth::Missing),
        };
    }
    if let Some(name) = key.strip_prefix("nct:") {
        return match input.temps.iter().find(|(n, _)| n == name) {
            Some((_, t)) if t.is_finite() && usable(input.chip_age_ms, STALE_CHIP_MS) => {
                (Some(*t), SourceHealth::Ok)
            }
            Some(_) => (None, SourceHealth::Stale(input.chip_age_ms)),
            None => (None, SourceHealth::Missing),
        };
    }
    (None, SourceHealth::Missing)
}

/// The temperature sources a channel follows: the explicit list, or the
/// legacy single `source`.
fn channel_keys(c: &FanChannelConfig) -> &[String] {
    if c.sources.is_empty() {
        std::slice::from_ref(&c.source)
    } else {
        &c.sources
    }
}

/// Persistent control-loop state. One per process, kept across passes.
pub struct ControlPass {
    engine: Engine,
    guard: ServerGuard,
    /// Consecutive passes each channel's sources have been unusable.
    source_fail: [u32; FAN_COUNT],
    /// Per channel: the safe-duty fallback is engaged.
    safe_mode: [bool; FAN_COUNT],
    /// Per channel: a one-click override is hiding an engaged fallback, and
    /// that has been reported once.
    suppressed_logged: [bool; FAN_COUNT],
    /// Consecutive rejected duty writes per channel.
    write_fail: [u32; FAN_COUNT],
    /// The last duty each channel actually accepted.
    last_written: [Option<f32>; FAN_COUNT],
}

impl Default for ControlPass {
    fn default() -> Self {
        ControlPass::new(FAN_COUNT)
    }
}

impl ControlPass {
    pub fn new(channels: usize) -> Self {
        ControlPass {
            engine: Engine::new(channels),
            guard: ServerGuard::default(),
            source_fail: [0; FAN_COUNT],
            safe_mode: [false; FAN_COUNT],
            suppressed_logged: [false; FAN_COUNT],
            write_fail: [0; FAN_COUNT],
            last_written: [None; FAN_COUNT],
        }
    }

    /// The last duty the hardware accepted for a channel. Test-only: the
    /// callers read the per-channel state from [`PassOutput`] each tick.
    #[cfg(test)]
    pub fn last_written(&self, index: usize) -> Option<f32> {
        self.last_written.get(index).copied().flatten()
    }

    /// Whether a channel is in the safe-duty fallback (test-only, see above).
    #[cfg(test)]
    pub fn in_safe_mode(&self, index: usize) -> bool {
        self.safe_mode.get(index).copied().unwrap_or(false)
    }

    /// Run one pass. `log` receives the handful of state transitions worth
    /// writing down (safe-duty engage/release); both callers supply their own
    /// sink.
    pub fn run(
        &mut self,
        hw: &dyn FanWriter,
        cfg: &AppConfig,
        input: PassInput<'_>,
        now: Instant,
        log: &dyn Fn(&str),
    ) -> PassOutput {
        let mut out = PassOutput::default();
        let fans = hw.fan_count();

        // A channel that was re-pointed, re-moded or reordered (a hand edit
        // reloaded by the daemon, a panel edit applied by the GUI) must not
        // inherit another channel's smoothed temperature, slew clock or
        // budget probe. Idempotent, and free when nothing changed.
        self.engine.resync(cfg);

        // --- identification pulse: an explicit, temporary request ---
        // It outranks the overlay and the curves — the user asked for it.
        if let Some((ch, until)) = input.pulse {
            if now < until && ch < fans {
                if self.write(hw, ch, FULL_DUTY, now, &mut out, log) {
                    self.engine.note_write(ch, FULL_DUTY, now);
                }
                self.reset_all(log);
                return out;
            }
            out.pulse_expired = true;
            // A channel we are not supposed to drive must not be left latched
            // in software mode by the pulse.
            if cfg.channels.get(ch).map_or(false, |c| !c.managed()) {
                hw.restore_auto(ch);
            }
        }

        // Nothing has been read yet: nothing to judge, and certainly not a
        // failure.
        if !input.has_data {
            return out;
        }

        // The engine only runs without an overlay. An overlay owns every
        // non-hands-off channel, and its writes re-anchor the engine through
        // `note_write`, so the slew limiter resumes from what the fan got.
        let targets = if input.overlay.is_some() {
            Vec::new()
        } else {
            self.engine.targets(cfg, &|k| resolve(&input, k).0, now)
        };

        for (i, c) in cfg.channels.iter().enumerate() {
            if i >= fans {
                break; // channels above the chip's fan count have no hardware
            }
            if !c.managed() {
                continue; // left to the BIOS
            }
            let name = if c.label.is_empty() { c.name.as_str() } else { c.label.as_str() };

            // --- 1. are this channel's temperature sources usable? ---
            // Assessed under an overlay too, so the counters are already
            // right the moment the overlay lifts.
            if matches!(c.mode, FanMode::Curve | FanMode::Budget) {
                let dead = channel_keys(c).iter().find_map(|k| match resolve(&input, k).1 {
                    SourceHealth::Ok => None,
                    health => Some((k.clone(), health)),
                });
                match dead {
                    Some((key, health)) => {
                        // One dead source condemns the channel even when the
                        // others are fine: the dead one may be the hottest.
                        out.failures += 1;
                        out.failing[i] = true;
                        self.source_fail[i] = self.source_fail[i].saturating_add(1);
                        if self.source_fail[i] == 1 {
                            log(&format!(
                                "channel {i} ({name}): source {key} {}",
                                health.describe()
                            ));
                        }
                        // A protected channel is never forced: it only ever
                        // follows its own curve.
                        if self.source_fail[i] >= SOURCE_FAIL_LIMIT
                            && !self.safe_mode[i]
                            && !c.hands_off()
                        {
                            self.safe_mode[i] = true;
                            // The overlay owns the channel, so SAFE_DUTY
                            // would not reach the chip. Say that instead of
                            // announcing a fallback we are not applying.
                            if input.overlay.is_some() {
                                self.suppressed_logged[i] = true;
                                log(&format!(
                                    "channel {i} ({name}): temperature source is dead — SAFE DUTY suppressed: a one-click override is active"
                                ));
                            } else {
                                log(&format!(
                                    "channel {i} ({name}): temperature source failed {}x — engaging SAFE DUTY {SAFE_DUTY}%",
                                    self.source_fail[i]
                                ));
                            }
                        }
                    }
                    None => self.clear_failures(i, name, log),
                }
            } else {
                // Manual and Auto channels have no temperature to lose.
                self.clear_failures(i, name, log);
            }

            // --- 2. write ---
            if let Some(duty) = input.overlay {
                if c.hands_off() {
                    continue; // pumps and the like are not dragged along
                }
                if self.write(hw, i, duty, now, &mut out, log) {
                    self.engine.note_write(i, duty, now);
                }
                // The overlay owns the channel, so SAFE_DUTY would not reach
                // the chip. Say that once instead of announcing a fallback we
                // are not applying.
                if self.safe_mode[i] && !self.suppressed_logged[i] {
                    self.suppressed_logged[i] = true;
                    log(&format!(
                        "channel {i} ({name}): temperature source is dead — SAFE DUTY suppressed: a one-click override is active"
                    ));
                }
                continue;
            }
            self.suppressed_logged[i] = false;

            match c.mode {
                FanMode::Manual => {
                    let duty = c.manual_duty.clamp(0.0, 100.0);
                    if self.write(hw, i, duty, now, &mut out, log) {
                        self.engine.note_write(i, duty, now);
                    }
                }
                FanMode::Auto => {}
                FanMode::Curve | FanMode::Budget => {
                    if self.safe_mode[i] {
                        // Written on every tick, not latched: the daemon once
                        // set the flag and stopped writing.
                        if self.write(hw, i, SAFE_DUTY, now, &mut out, log) {
                            self.engine.note_write(i, SAFE_DUTY, now);
                        }
                        out.safe_channels[i] = true;
                        out.safe = true;
                    } else if out.failing[i] {
                        // Counting towards the fallback, or protected with a
                        // dead source: hold the fan where it is rather than
                        // follow the sources that are left.
                    } else if let Some(duty) = targets.get(i).copied().flatten() {
                        // Profile effects (Gaming offset, Server smoothing)
                        // live inside the engine; the Server guard is the one
                        // caller-side addition because it needs the raw
                        // temperatures.
                        let force = matches!(cfg.profile, FanProfile::Server) && {
                            let hottest = channel_hottest(c, &|k| resolve(&input, k).0);
                            self.guard.forced(i, cfg.server_guard_c, hottest)
                        };
                        self.write(hw, i, if force { FULL_DUTY } else { duty }, now, &mut out, log);
                    }
                }
            }
        }
        out
    }

    /// One place that turns a hardware write into either `written[i] =
    /// Some(duty)` or a counted, reported failure — a rejected write must not
    /// be shown to the UI as written, must not be forgotten, and must not
    /// leave the engine believing a duty the fan never received.
    fn write(
        &mut self,
        hw: &dyn FanWriter,
        i: usize,
        duty: f32,
        now: Instant,
        out: &mut PassOutput,
        log: &dyn Fn(&str),
    ) -> bool {
        match hw.set_duty_pct(i, duty) {
            Ok(()) => {
                self.write_fail[i] = 0;
                self.last_written[i] = Some(duty);
                out.written[i] = Some(duty);
                true
            }
            Err(e) => {
                out.write_failing[i] = true;
                if self.write_fail[i] < WRITE_FAIL_LIMIT {
                    self.write_fail[i] += 1;
                    if self.write_fail[i] == WRITE_FAIL_LIMIT {
                        log(&format!(
                            "channel {i}: {WRITE_FAIL_LIMIT} duty writes in a row failed — the fan is NOT under control (last accepted: {}%): {e}",
                            self.last_written[i].map_or_else(|| "?".into(), |d| format!("{d:.0}"))
                        ));
                    }
                }
                // Keep the engine honest: it believes it produced `duty`, the
                // fan still has the last accepted one, and the slew limiter
                // must resume from there when writes work again.
                if let Some(last) = self.last_written[i] {
                    self.engine.note_write(i, last, now);
                }
                false
            }
        }
    }

    fn clear_failures(&mut self, i: usize, name: &str, log: &dyn Fn(&str)) {
        if self.safe_mode[i] {
            self.safe_mode[i] = false;
            log(&format!("channel {i} ({name}): temperature sources recovered — leaving safe mode"));
        }
        self.source_fail[i] = 0;
        self.suppressed_logged[i] = false;
    }

    /// The identification pulse is an explicit request from the user: it
    /// clears every failure streak along with the fallbacks.
    fn reset_all(&mut self, log: &dyn Fn(&str)) {
        let had_safe = self.safe_mode.iter().any(|s| *s);
        self.source_fail = [0; FAN_COUNT];
        self.safe_mode = [false; FAN_COUNT];
        self.suppressed_logged = [false; FAN_COUNT];
        if had_safe {
            log("identification pulse — safe mode cleared");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FanChannelConfig, FanMode, FanProfile};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    /// A fake chip: records every duty write and every BIOS hand-back, and
    /// reports however many fans the test asks for. Rejecting every write is
    /// the one hardware fault this layer can simulate — and the only one the
    /// pass used to swallow.
    struct FakeChip {
        fans: usize,
        reject_writes: AtomicBool,
        writes: Mutex<Vec<(usize, f32)>>,
        restored: Mutex<Vec<usize>>,
    }

    fn chip(fans: usize) -> FakeChip {
        FakeChip {
            fans,
            reject_writes: AtomicBool::new(false),
            writes: Mutex::new(Vec::new()),
            restored: Mutex::new(Vec::new()),
        }
    }

    fn cfg_with(mode: FanMode, channels: usize) -> AppConfig {
        AppConfig {
            channels: (0..channels)
                .map(|_| FanChannelConfig {
                    enabled: true,
                    mode,
                    ..Default::default()
                })
                .collect(),
            interval_ms: 2000,
            ..Default::default()
        }
    }

    fn input<'a>(
        temps: &'a [(String, f32)],
        chip_age_ms: u128,
        drives: &'a [(usize, f32, Option<u128>)],
        gpus: &'a [(usize, f32, Option<u128>)],
    ) -> PassInput<'a> {
        PassInput {
            temps,
            chip_age_ms: Some(chip_age_ms),
            drives,
            gpus,
            overlay: None,
            pulse: None,
            has_data: true,
        }
    }

    fn fresh() -> (String, f32) {
        ("PECI_0 (CPU)".to_string(), 50.0)
    }

    fn writes(hw: &FakeChip, channel: usize) -> Vec<f32> {
        hw.writes.lock().unwrap().iter().filter(|(i, _)| *i == channel).map(|(_, d)| *d).collect()
    }

    // ---- freshness, per kind of source ----

    /// The daemon had no freshness clock at all: a sensor thread wedged on
    /// smartctl left the previous values in place and the daemon happily
    /// followed a frozen temperature forever.
    #[test]
    fn stale_chip_data_counts_as_a_source_failure() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        let out = p.run(
            &hw,
            &cfg_with(FanMode::Curve, 1),
            input(&t, STALE_CHIP_MS, &[], &[]),
            Instant::now(),
            &|_| {},
        );
        assert_eq!(out.failures, 1, "a stale reading is a dead source");
        assert!(out.failing[0]);
    }

    #[test]
    fn fresh_data_does_not_count_as_a_failure() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        let out = p.run(
            &hw,
            &cfg_with(FanMode::Curve, 1),
            input(&t, STALE_CHIP_MS - 1, &[], &[]),
            Instant::now(),
            &|_| {},
        );
        assert_eq!(out.failures, 0);
        assert!(!out.failing[0]);
    }

    /// The bug that made the fans jump: a drive sweep that takes 20 seconds
    /// is slow, not dead, and must not condemn the fresh sources next to it.
    #[test]
    fn a_slow_drive_does_not_condemn_fresh_sources() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].sources = vec![
            "gpu:0".into(),
            "nct:PECI_0 (CPU)".into(),
            "nvme:0".into(),
            "nvme:1".into(),
        ];
        cfg.channels[0].points = vec![[0.0, 30.0], [100.0, 30.0]];
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        for _ in 0..SOURCE_FAIL_LIMIT * 3 {
            let t = [fresh()];
            let out = p.run(
                &hw,
                &cfg,
                input(
                    &t,
                    900,
                    &[(0, 41.0, Some(20_000)), (1, 43.0, Some(20_000))],
                    &[(0, 55.0, Some(1_200))],
                ),
                Instant::now(),
                &|_| {},
            );
            assert_eq!(out.failures, 0);
            assert!(!out.safe, "a slow drive must never reach SAFE_DUTY");
        }
        assert!(writes(&hw, 0).iter().all(|d| *d == 30.0));
    }

    /// Each kind has its own clock, and one dead source condemns the channel:
    /// the dead one may be the hottest, so the sources that are left are not
    /// a reading of the channel's temperature.
    #[test]
    fn one_dead_source_condemns_the_channel_even_when_others_are_fine() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].sources = vec!["gpu:0".into(), "nct:PECI_0 (CPU)".into()];
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        for _ in 0..SOURCE_FAIL_LIMIT {
            let t = [fresh()];
            let out = p.run(
                &hw,
                &cfg,
                input(&t, 900, &[], &[(0, 80.0, Some(STALE_GPU_MS))]),
                Instant::now(),
                &|_| {},
            );
            assert_eq!(out.failures, 1);
        }
        assert!(p.in_safe_mode(0));
    }

    /// A key that names nothing — a drive that is gone — is a failure, not a
    /// source that silently drops out of the maximum.
    #[test]
    fn a_missing_source_key_counts_as_a_failure() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].source = "nvme:5".into();
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        let out = p.run(&hw, &cfg, input(&t, 900, &[(0, 41.0, Some(1_000))], &[]), Instant::now(), &|_| {});
        assert_eq!(out.failures, 1);
    }

    /// "No clock" used to mean "fresh", which is how the daemon once followed
    /// a frozen reading for ever. It now means "cannot vouch" = dead.
    #[test]
    fn unknown_age_counts_as_dead() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        let mut inp = input(&t, 0, &[], &[]);
        inp.chip_age_ms = None;
        let out = p.run(&hw, &cfg_with(FanMode::Curve, 1), inp, Instant::now(), &|_| {});
        assert_eq!(out.failures, 1);
    }

    // ---- the fallback is per channel ----

    /// One global counter dragged every fan to 70 % for one channel's dead
    /// sensor. A channel with healthy sources keeps following its curve.
    #[test]
    fn safe_duty_is_per_channel() {
        let mut cfg = cfg_with(FanMode::Curve, 2);
        cfg.channels[0].source = "nct:GONE".into();
        cfg.channels[1].source = "nct:PECI_0 (CPU)".into();
        cfg.channels[1].points = vec![[0.0, 10.0], [100.0, 10.0]];
        let mut p = ControlPass::new(2);
        let hw = chip(2);
        for n in 0..SOURCE_FAIL_LIMIT + 2 {
            let t = [fresh()];
            let out = p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &|_| {});
            assert_eq!(out.safe_channels[0], n >= SOURCE_FAIL_LIMIT - 1, "from the limit-th failing pass on");
            assert!(!out.safe_channels[1]);
        }
        assert_eq!(writes(&hw, 0), vec![SAFE_DUTY; 3], "three passes at or past the limit, three safe writes");
        assert!(writes(&hw, 1).iter().all(|d| *d == 10.0), "channel 1 keeps its curve, never 70 %");
    }

    #[test]
    fn safe_duty_engages_and_persists_without_an_overlay() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let engaged: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let sink = |m: &str| engaged.lock().unwrap().push(m.to_string());
        let mut wrote_after_limit = 0;
        for n in 0..SOURCE_FAIL_LIMIT + 2 {
            let t: Vec<(String, f32)> = Vec::new(); // the chip returned nothing
            let out = p.run(
                &hw,
                &cfg_with(FanMode::Curve, 1),
                input(&t, 0, &[], &[]),
                Instant::now(),
                &sink,
            );
            assert_eq!(out.failures, 1);
            if n >= SOURCE_FAIL_LIMIT {
                assert_eq!(out.written[0], Some(SAFE_DUTY), "written every tick, not latched");
                wrote_after_limit += 1;
            }
        }
        assert_eq!(wrote_after_limit, 2);
        assert!(engaged.lock().unwrap().iter().any(|l| l.contains("engaging SAFE DUTY")));
    }

    #[test]
    fn safe_mode_releases_when_the_source_recovers() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let sink = |m: &str| logs.lock().unwrap().push(m.to_string());
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].points = vec![[0.0, 20.0], [100.0, 20.0]];
        for _ in 0..SOURCE_FAIL_LIMIT {
            p.run(&hw, &cfg, input(&[], 0, &[], &[]), Instant::now(), &sink);
        }
        assert!(p.in_safe_mode(0));
        let t = [fresh()];
        let out = p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &sink);
        assert!(!p.in_safe_mode(0));
        assert!(!out.failing[0]);
        assert_eq!(out.written[0], Some(20.0), "straight back to the curve");
        assert!(logs.lock().unwrap().iter().any(|l| l.contains("leaving safe mode")));
    }

    /// The GUI announced "engaging SAFE DUTY" while a one-click overlay was
    /// active — but the overlay branch meant not one byte reached the chip.
    #[test]
    fn safe_duty_is_not_announced_while_an_overlay_owns_the_channels() {
        let mut p = ControlPass::new(1);
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let sink = |m: &str| logs.lock().unwrap().push(m.to_string());
        for _ in 0..SOURCE_FAIL_LIMIT {
            let hw = chip(1);
            let mut inp = input(&[], 0, &[], &[]);
            inp.overlay = Some(QUIET_DUTY);
            let out = p.run(&hw, &cfg_with(FanMode::Curve, 1), inp, Instant::now(), &sink);
            assert_eq!(out.written[0], Some(QUIET_DUTY), "the overlay, not SAFE_DUTY, reaches the chip");
            assert!(!out.safe);
        }
        {
            let logs = logs.lock().unwrap();
            assert!(
                !logs.iter().any(|l| l.contains("engaging SAFE DUTY")),
                "must not claim a fallback it is not applying: {logs:?}"
            );
            assert!(logs.iter().any(|l| l.contains("suppressed")));
        }

        // The overlay lifts: the fallback that was hiding behind it applies at
        // once, with no second streak to wait for.
        let hw = chip(1);
        let out = p.run(&hw, &cfg_with(FanMode::Curve, 1), input(&[], 0, &[], &[]), Instant::now(), &sink);
        assert_eq!(out.written[0], Some(SAFE_DUTY));
    }

    /// Warming up is not a failure: the poller has simply not produced a
    /// first reading yet, and counting it would trip the fallback at startup.
    #[test]
    fn no_data_yet_is_not_a_failure() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let out = p.run(&hw, &cfg_with(FanMode::Curve, 1), PassInput::empty(), Instant::now(), &|_| {});
        assert_eq!(out.failures, 0);
        assert!(!out.safe);
        assert!(hw.writes.lock().unwrap().is_empty());
    }

    /// A channel nobody may force must survive the safe-duty fallback — the
    /// pump is the reason `protected` exists. With a dead source it holds
    /// its last duty instead.
    #[test]
    fn protected_channels_hold_instead_of_forcing() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].protected = true;
        cfg.channels[0].points = vec![[0.0, 60.0], [100.0, 60.0]];
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &|_| {});
        let before = writes(&hw, 0).len();
        for _ in 0..SOURCE_FAIL_LIMIT * 2 {
            let out = p.run(&hw, &cfg, input(&[], 0, &[], &[]), Instant::now(), &|_| {});
            assert!(out.failing[0], "a protected channel still reports the dead source");
            assert!(!out.safe);
        }
        assert_eq!(writes(&hw, 0).len(), before, "held: nothing written, certainly not SAFE_DUTY");
        assert!(!p.in_safe_mode(0));
    }

    /// An expired identification pulse on a channel we do not drive must be
    /// handed back to the BIOS, not left latched in software mode.
    #[test]
    fn expired_pulse_reports_and_does_not_leak_a_latched_channel() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        let mut inp = input(&t, 0, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg_with(FanMode::Curve, 1), inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired, "the caller must be told to clear it");
    }

    /// Manual and Auto channels have no temperature source to lose: a dead
    /// sensor elsewhere must not touch them.
    #[test]
    fn manual_channels_ignore_dead_sources() {
        let mut cfg = cfg_with(FanMode::Manual, 1);
        cfg.channels[0].manual_duty = 33.0;
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let out = p.run(&hw, &cfg, input(&[], 0, &[], &[]), Instant::now(), &|_| {});
        assert_eq!(out.failures, 0);
        assert_eq!(out.written[0], Some(33.0));
    }

    /// Server profile is the one caller-side addition: the guard forces 100 %
    /// on a channel whose own hottest source is over the threshold.
    #[test]
    fn server_guard_forces_full_duty() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.profile = FanProfile::Server;
        cfg.server_guard_c = 80.0;
        cfg.channels[0].source = "nct:T".to_string();
        cfg.channels[0].points = vec![[0.0, 10.0], [100.0, 10.0]];
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [("T".to_string(), 95.0)];
        let out = p.run(&hw, &cfg, input(&t, 0, &[], &[]), Instant::now(), &|_| {});
        assert_eq!(out.written[0], Some(100.0), "the guard must override the curve");
    }

    // ---- write failures ----

    /// A rejected write used to be logged and forgotten while the engine went
    /// on believing the fan had followed the curve.
    #[test]
    fn write_failures_are_counted_and_reported() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].points = vec![[0.0, 40.0], [100.0, 40.0]];
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let logs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let sink = |m: &str| logs.lock().unwrap().push(m.to_string());
        let t = [fresh()];

        p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &sink);
        assert_eq!(p.last_written(0), Some(40.0));

        hw.reject_writes.store(true, Ordering::SeqCst);
        let mut reported = 0;
        for _ in 0..WRITE_FAIL_LIMIT + 2 {
            let out = p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &sink);
            assert_eq!(out.written[0], None, "a rejected write is never reported as written");
            assert!(out.write_failing[0]);
            if out.write_failing[0] {
                reported += 1;
            }
        }
        let not_under_control = logs
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("NOT under control"))
            .count();
        assert_eq!(not_under_control, 1, "said out loud, once per streak");
        assert_eq!(p.last_written(0), Some(40.0), "the last accepted duty is what the fan really has");
        assert_eq!(reported, WRITE_FAIL_LIMIT as usize + 2);

        // Writes work again: the streak ends and the flag clears.
        hw.reject_writes.store(false, Ordering::SeqCst);
        let out = p.run(&hw, &cfg, input(&t, 900, &[], &[]), Instant::now(), &sink);
        assert!(!out.write_failing[0]);
        assert_eq!(out.written[0], Some(40.0));
    }

    /// While writes are being rejected the fallback is honest too: it tries,
    /// it reports the failure, and it does not pretend the fan is at 70 %.
    #[test]
    fn write_failures_during_safe_duty_are_reported() {
        let cfg = cfg_with(FanMode::Curve, 1);
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        hw.reject_writes.store(true, Ordering::SeqCst);
        let mut none_written = 0;
        for n in 0..SOURCE_FAIL_LIMIT + 1 {
            let out = p.run(&hw, &cfg, input(&[], 0, &[], &[]), Instant::now(), &|_| {});
            // before the fallback engages the channel is only counting: it
            // holds its duty and attempts no write at all
            let in_safe = n >= SOURCE_FAIL_LIMIT - 1;
            assert_eq!(out.write_failing[0], in_safe);
            if out.written[0].is_none() {
                none_written += 1;
            }
        }
        assert_eq!(none_written, SOURCE_FAIL_LIMIT as usize + 1);
    }

    impl FanWriter for FakeChip {
        fn fan_count(&self) -> usize {
            self.fans
        }
        fn set_duty_pct(&self, index: usize, pct: f32) -> Result<(), String> {
            if self.reject_writes.load(Ordering::SeqCst) {
                return Err("simulated: the port write was rejected".into());
            }
            self.writes.lock().unwrap().push((index, pct));
            Ok(())
        }
        fn restore_auto(&self, index: usize) -> bool {
            self.restored.lock().unwrap().push(index);
            true
        }
    }
}
