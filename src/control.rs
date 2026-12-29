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
use crate::config::{fan_control_locked, AppConfig, FanChannelConfig, FanMode, FanProfile};
use crate::nct::{Nct, MAX_CONTROL_CHANNELS};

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
    /// CPU temperatures from the MSRs (`Tctl` on AMD, one `LPn` per logical
    /// processor on Intel). The `cpu:IDX` source kind: the ITE SuperIO family
    /// exposes no PECI mirror at all, so on those boards the chip's own
    /// `Temperature #n` list has nothing that means "CPU" and a channel bound
    /// to a PECI key would sit dead forever.
    pub cpu: &'a [(String, f32)],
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
            cpu: &[],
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
    pub written: [Option<f32>; MAX_CONTROL_CHANNELS],
    /// [`SAFE_DUTY`] was written to at least one channel this tick.
    pub safe: bool,
    /// Per channel: in the safe-duty fallback right now.
    pub safe_channels: [bool; MAX_CONTROL_CHANNELS],
    /// Per channel: a temperature source is dead, counting towards the
    /// fallback (and already past the limit when `safe_channels` is set).
    pub failing: [bool; MAX_CONTROL_CHANNELS],
    /// Per channel: the last duty write was rejected by the hardware.
    pub write_failing: [bool; MAX_CONTROL_CHANNELS],
    /// The pulse window closed this tick; the caller should clear it.
    pub pulse_expired: bool,
    /// A channel handed back to the BIOS after a pulse could not be restored;
    /// the caller should keep the pulse slot alive so the next pass retries.
    pub pulse_handback_failed: bool,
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
    if let Some(idx) = key.strip_prefix("cpu:") {
        // `cpu:0` = the primary CPU temperature (`Tctl` on AMD, the hottest
        // logical processor on Intel); `cpu:NAME` = one exact entry.
        let found = match idx.parse::<usize>() {
            Ok(i) => input.cpu.get(i),
            Err(_) => input.cpu.iter().find(|(n, _)| n == idx),
        };
        return match found {
            Some((_, t)) if t.is_finite() && usable(input.chip_age_ms, STALE_CHIP_MS) => {
                (Some(*t), SourceHealth::Ok)
            }
            Some(_) => (None, SourceHealth::Stale(input.chip_age_ms)),
            None => (None, SourceHealth::Missing),
        };
    }
    if let Some(name) = key.strip_prefix("nct:") {
        if let Some((_, t)) = input.temps.iter().find(|(n, _)| n == name) {
            return if t.is_finite() && usable(input.chip_age_ms, STALE_CHIP_MS) {
                (Some(*t), SourceHealth::Ok)
            } else {
                (None, SourceHealth::Stale(input.chip_age_ms))
            };
        }
        // A board whose SuperIO exposes no PECI mirror (the whole ITE family)
        // has no `PECI_0 (CPU)` entry, so a PECI-bound key used to resolve
        // Missing → after SOURCE_FAIL_LIMIT passes the channel was pushed to
        // SAFE_DUTY 70 % and stayed there. "PECI" means "the CPU": fall back
        // to the MSR reading instead of leaving the channel dead.
        if name.contains("PECI") {
            if let Some((_, t)) = input.cpu.first() {
                return if t.is_finite() && usable(input.chip_age_ms, STALE_CHIP_MS) {
                    (Some(*t), SourceHealth::Ok)
                } else {
                    (None, SourceHealth::Stale(input.chip_age_ms))
                };
            }
        }
        return (None, SourceHealth::Missing);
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
    source_fail: [u32; MAX_CONTROL_CHANNELS],
    /// Per channel: the safe-duty fallback is engaged.
    safe_mode: [bool; MAX_CONTROL_CHANNELS],
    /// Per channel: a one-click override is hiding an engaged fallback, and
    /// that has been reported once.
    suppressed_logged: [bool; MAX_CONTROL_CHANNELS],
    /// Consecutive rejected duty writes per channel.
    write_fail: [u32; MAX_CONTROL_CHANNELS],
    /// The last duty each channel actually accepted.
    last_written: [Option<f32>; MAX_CONTROL_CHANNELS],
    /// Whether an identification pulse handed a channel back to the BIOS
    /// failed on the previous pass, so the failure is logged once per streak.
    pulse_handback_logged: bool,
}

impl Default for ControlPass {
    fn default() -> Self {
        ControlPass::new(MAX_CONTROL_CHANNELS)
    }
}

impl ControlPass {
    pub fn new(channels: usize) -> Self {
        ControlPass {
            engine: Engine::new(channels),
            guard: ServerGuard::default(),
            source_fail: [0; MAX_CONTROL_CHANNELS],
            safe_mode: [false; MAX_CONTROL_CHANNELS],
            suppressed_logged: [false; MAX_CONTROL_CHANNELS],
            write_fail: [0; MAX_CONTROL_CHANNELS],
            last_written: [None; MAX_CONTROL_CHANNELS],
            pulse_handback_logged: false,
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
        self.guard.resync(cfg);

        // --- identification pulse: an explicit, temporary request ---
        // It outranks the overlay and the curves — the user asked for it —
        // but it is still a fan write, so it obeys the same `managed()` and
        // laptop lock-out gates as every other path.
        if let Some((ch, until)) = input.pulse {
            let managed = cfg.channels.get(ch).map_or(false, |c| c.managed())
                && !fan_control_locked();
            if now < until && ch < fans && managed {
                if self.write(hw, ch, FULL_DUTY, now, &mut out, log) {
                    self.engine.note_write(ch, FULL_DUTY, now);
                }
                self.reset_all(log);
                return out;
            }
            out.pulse_expired = true;
            // Whoever owns the channel after the pulse must get it back — the
            // pulse put it into software mode at 100 %, and three cases here
            // would otherwise leave it latched there for good:
            // * an unmanaged channel (disabled, or under the laptop lock-out):
            //   nothing in the pass ever writes it again;
            // * a managed Auto channel: the loop below writes Auto channels
            //   nothing — the BIOS owns it again, so hand it back;
            // * a managed non-Auto channel while still warming up: the
            //   `has_data` gate below returns before any write, so the pulse's
            //   100 % would outlive the window the user asked for.
            // Only a managed channel the loop re-drives below keeps its
            // software mode. If the hand-back fails, say so and keep reporting
            // `pulse_expired` so the caller keeps the pulse and the next pass
            // retries instead of losing the originals.
            let loop_drives = input.has_data
                && cfg.channels.get(ch).map_or(false, |c| c.mode != FanMode::Auto);
            if ch >= fans || (managed && loop_drives) {
                // the loop re-drives the channel below, or there is no
                // hardware behind it: nothing to hand back
                self.pulse_handback_logged = false;
            } else if hw.restore_auto(ch) {
                // The BIOS owns the channel again: the pass no longer knows
                // what duty the fan has, and a stale entry would brand the
                // next pulse's legitimate "nothing to restore" as a failure.
                self.last_written[ch] = None;
                self.pulse_handback_logged = false;
            } else {
                // `false` also means "nothing to restore": only complain and
                // keep retrying when we actually wrote the channel (so a
                // hand-back really was owed).
                if self.last_written.get(ch).copied().flatten().is_some() {
                    out.pulse_handback_failed = true;
                    if !self.pulse_handback_logged {
                        self.pulse_handback_logged = true;
                        log(&format!(
                            "channel {ch}: identification pulse hand-back to BIOS failed — will retry"
                        ));
                    }
                } else {
                    self.pulse_handback_logged = false;
                }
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
                        let duty = if force { FULL_DUTY } else { duty };
                        if self.write(hw, i, duty, now, &mut out, log) {
                            self.engine.note_write(i, duty, now);
                        }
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
        self.source_fail = [0; MAX_CONTROL_CHANNELS];
        self.safe_mode = [false; MAX_CONTROL_CHANNELS];
        self.suppressed_logged = [false; MAX_CONTROL_CHANNELS];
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
    use std::sync::{Arc, Mutex};

    /// A fake chip: records every duty write and every BIOS hand-back, and
    /// reports however many fans the test asks for. Rejecting every write is
    /// the one hardware fault this layer can simulate — and the only one the
    /// pass used to swallow.
    struct FakeChip {
        fans: usize,
        reject_writes: AtomicBool,
        writes: Mutex<Vec<(usize, f32)>>,
        restored: Mutex<Vec<usize>>,
        /// When false, `restore_auto` reports failure (e.g. refused port write).
        restore_ok: Arc<AtomicBool>,
    }

    fn chip(fans: usize) -> FakeChip {
        FakeChip {
            fans,
            reject_writes: AtomicBool::new(false),
            writes: Mutex::new(Vec::new()),
            restored: Mutex::new(Vec::new()),
            restore_ok: Arc::new(AtomicBool::new(true)),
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
            cpu: &[],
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

    /// An identification pulse must obey `enabled: false` and the laptop
    /// lock-out just like every other write path, and hand the channel back.
    #[test]
    fn pulse_obeys_managed_and_lockout() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].enabled = false;
        let mut inp = input(&[], 0, &[], &[]);
        inp.pulse = Some((0, Instant::now() + std::time::Duration::from_secs(3)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(writes(&hw, 0).is_empty(), "disabled channel must not be driven");
        assert!(out.pulse_expired, "and the pulse must be cleared");
        assert_eq!(*hw.restored.lock().unwrap(), vec![0], "handed back to BIOS");
    }

    /// An expired pulse on a managed Auto channel must be handed back too:
    /// the loop writes Auto channels nothing, so nothing else ever would and
    /// the fan would stay latched at the pulse's 100 % in software mode.
    #[test]
    fn expired_pulse_hands_a_managed_auto_channel_back_to_the_bios() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let cfg = cfg_with(FanMode::Auto, 1);
        let t = [fresh()];
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(!out.pulse_handback_failed);
        assert_eq!(*hw.restored.lock().unwrap(), vec![0], "Auto channel handed back");
        assert!(writes(&hw, 0).is_empty(), "the loop writes Auto channels nothing");
    }

    /// An expired pulse while the first reading has not arrived yet must not
    /// leave the pulse's 100 % latched either: the `has_data` gate below
    /// returns before any write, so the channel is handed back and the loop
    /// re-drives it (with a fresh capture) once data arrives.
    #[test]
    fn expired_pulse_during_warmup_is_handed_back() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let cfg = cfg_with(FanMode::Curve, 1);
        let mut inp = PassInput::empty();
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(!out.pulse_handback_failed);
        assert_eq!(
            *hw.restored.lock().unwrap(),
            vec![0],
            "handed back while still warming up"
        );
    }

    /// A managed channel the loop re-drives keeps its software mode: no BIOS
    /// hand-back happens, the curve duty follows right in the same pass.
    #[test]
    fn expired_pulse_on_a_driven_channel_is_re_driven_not_restored() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].points = vec![[0.0, 30.0], [100.0, 30.0]];
        let t = [fresh()];
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(hw.restored.lock().unwrap().is_empty(), "the loop owns the channel");
        assert_eq!(out.written[0], Some(30.0), "re-driven from the curve");
    }

    /// A failed hand-back after a pulse must be reported to the caller so the
    /// pulse is retried instead of leaving the fan latched in software mode.
    #[test]
    fn failed_pulse_handback_is_reported_and_retried() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].enabled = false;
        let t = [fresh()];
        // First drive the channel with a legal pulse, then disable it.
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() + std::time::Duration::from_secs(3)));
        p.run(&hw, &cfg_with(FanMode::Curve, 1), inp, Instant::now(), &|_| {});
        assert_eq!(writes(&hw, 0), vec![FULL_DUTY]);

        hw.restore_ok.store(false, Ordering::SeqCst);
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(out.pulse_handback_failed, "caller must keep retrying");

        hw.restore_ok.store(true, Ordering::SeqCst);
        let mut inp2 = input(&t, 900, &[], &[]);
        inp2.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp2, Instant::now(), &|_| {});
        assert!(!out.pulse_handback_failed, "hand-back succeeded");
        assert_eq!(hw.restored.lock().unwrap().len(), 2);
    }

    /// After a successful hand-back the pass no longer owes a restore. The
    /// real chip answers the next `restore_auto` with `false` ("nothing to
    /// restore"): with `last_written` never cleared, that false read as a
    /// failed hand-back, the failure flag stuck on and the UI never cleared
    /// the pulse slot again.
    #[test]
    fn a_spent_pulse_is_not_reported_as_a_failed_handback() {
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let t = [fresh()];
        // Pulse a managed channel to 100 %, then let it expire disabled: the
        // hand-back succeeds and the stale "last written" entry is dropped.
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() + std::time::Duration::from_secs(3)));
        p.run(&hw, &cfg_with(FanMode::Curve, 1), inp, Instant::now(), &|_| {});
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.channels[0].enabled = false;
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(!out.pulse_handback_failed);

        // The next pulse on the disabled channel: nothing was ever written to
        // it, and the chip reports "nothing to restore" — the pulse must be
        // cleared, not stuck reporting a failure for a write that never
        // happened.
        hw.restore_ok.store(false, Ordering::SeqCst);
        let mut inp = input(&t, 900, &[], &[]);
        inp.pulse = Some((0, Instant::now() - std::time::Duration::from_secs(1)));
        let out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert!(out.pulse_expired);
        assert!(!out.pulse_handback_failed, "nothing is owed: no failure");
        assert!(!out.write_failing[0]);
    }

    /// NCT668x has 8 control channels; an identification pulse on channel 7
    /// must not panic on the fixed-width state arrays.
    #[test]
    fn pulse_on_eighth_channel_does_not_panic() {
        let mut p = ControlPass::new(8);
        let hw = chip(8);
        let cfg = cfg_with(FanMode::Curve, 8);
        let mut inp = input(&[], 0, &[], &[]);
        inp.pulse = Some((7, Instant::now() + std::time::Duration::from_secs(3)));
        let _out = p.run(&hw, &cfg, inp, Instant::now(), &|_| {});
        assert_eq!(writes(&hw, 7), vec![FULL_DUTY], "eighth channel was driven");
    }

    /// ServerGuard forces 100 % on an over-threshold channel; `note_write`
    /// keeps the engine's slew clock honest when the guard releases.
    #[test]
    fn server_guard_forces_full_duty() {
        let mut cfg = cfg_with(FanMode::Curve, 1);
        cfg.profile = FanProfile::Server;
        cfg.server_guard_c = 80.0;
        cfg.channels[0].source = "nct:T".to_string();
        cfg.channels[0].points = vec![[0.0, 10.0], [100.0, 10.0]];
        cfg.channels[0].ramp_up_pct_s = 10.0;
        let mut p = ControlPass::new(1);
        let hw = chip(1);
        let hot = [("T".to_string(), 95.0)];
        let out = p.run(&hw, &cfg, input(&hot, 0, &[], &[]), Instant::now(), &|_| {});
        assert_eq!(out.written[0], Some(100.0), "the guard must override the curve");
        // Release with a cool reading: the engine must ramp down from 100 %,
        // proving the forced write was re-anchored through `note_write`.
        let cool = [("T".to_string(), 30.0)];
        let out2 = p.run(&hw, &cfg, input(&cool, 0, &[], &[]), Instant::now(), &|_| {});
        assert!(
            out2.written[0].unwrap() > 50.0 && out2.written[0].unwrap() < 100.0,
            "ramp down from the forced 100 %, not from the old 10 %: {:?}",
            out2.written[0]
        );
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
            self.restore_ok.load(Ordering::SeqCst)
        }
    }
}
