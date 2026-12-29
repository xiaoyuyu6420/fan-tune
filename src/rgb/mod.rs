//! Light (RGB) subsystem: transport → controller → segments → effects.
//!
//! Design rules this module follows (see the README's "RGB 灯控" section):
//!
//! * **never a second owner**: the profile file must exist before a single
//!   register is written, and `fantune-rgb.json` is only created by setup;
//! * **write only what changed** — the controller is told nothing unless a
//!   segment's colours actually moved, which makes static and slow effects
//!   free and keeps animations inside a measured transfer budget;
//! * **no effect logic here**: rendering lives in [`effects`], hardware in
//!   [`controller`]/[`transport`], so the pure parts stay unit-testable.

pub mod controller;
pub mod effects;
pub mod profile;
pub mod transport;

use crate::i18n;
use std::time::Instant;

pub use controller::{Output, OUTPUTS};
pub use effects::{Diffusion, Inputs, Missing, Segment, Shape, Strategy, Style};
pub use profile::RgbProfile;
pub use transport::{Device, OpenError};

/// Which segment (index) is currently being flashed by the 识别 button.
pub type Pulse = Option<(usize, Instant)>;

/// Consecutive failed render passes that trip the write circuit breaker.
/// Five passes at the 5 fps cap is one second of hammering the wire (each
/// failed pass resends 8–10 packets), at the 20 fps limit a quarter second —
/// long enough to ride out one bad frame, short enough not to spam errors
/// once the device is actually gone.
const FAILURE_LIMIT: u32 = 5;

/// Write-path health: how many render passes failed in a row, and whether the
/// breaker has tripped. A plain enum rather than scattered bools so
/// [`health_step`] can be a pure, unit-tested state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Health {
    Ok,
    /// `n` passes failed in a row; writes are still being attempted.
    Failing(u32),
    /// Tripped: the device is assumed gone. No more writes until
    /// [`RgbEngine::recover`] is called by hand.
    HardDown,
}

/// One transition of the failure circuit breaker. A failed pass extends the
/// streak (tripping the breaker at [`FAILURE_LIMIT`]), a clean pass resets it,
/// and a tripped breaker stays tripped through anything — recovery is a
/// deliberate `recover()` call, never an accident of one good frame.
fn health_step(prev: Health, pass_failed: bool) -> Health {
    if prev == Health::HardDown {
        return Health::HardDown; // manual recovery only
    }
    if !pass_failed {
        return Health::Ok;
    }
    let streak = match prev {
        Health::Failing(n) => n + 1,
        _ => 1,
    };
    if streak >= FAILURE_LIMIT {
        Health::HardDown
    } else {
        Health::Failing(streak)
    }
}

pub struct RgbEngine {
    /// `None` while the controller has been handed to the calibration tool or
    /// handed back to the board: WinUSB grants one handle per interface, so
    /// sharing means letting go.
    ctrl: Option<controller::Controller>,
    /// Remembered so the device can be re-opened after calibration.
    path: String,
    profile: RgbProfile,
    /// Last colours written per output — the change detector.
    last: [Option<Vec<[u8; 3]>>; OUTPUTS.len()],
    /// A segment held at full white to identify it (index, until).
    pub pulse: Pulse,
    /// While true the engine renders but never writes; used by the calibration
    /// wizard so it can drive the lights itself.
    pub paused: bool,
    /// Sensor keys that failed to resolve in the last pass (panel display).
    pub missing: Vec<String>,
    /// Writes performed since start, for the panel / diagnostics.
    pub writes: u64,
    /// Last error from the controller (kept so the panel can show it once).
    pub last_error: Option<String>,
    /// Set by [`RgbEngine::release`]/[`RgbEngine::suspend`]: the lights were
    /// handed back to the board, so nothing is written until `resume`.
    suspended: bool,
    /// Write-path circuit breaker state (see [`Health`]).
    health: Health,
}

impl RgbEngine {
    pub fn open(profile: RgbProfile) -> Result<RgbEngine, OpenError> {
        let ctrl = controller::Controller::open()?;
        let path = ctrl.path().to_string();
        Ok(RgbEngine {
            ctrl: Some(ctrl),
            path,
            profile,
            last: Default::default(),
            pulse: None,
            paused: false,
            missing: Vec::new(),
            writes: 0,
            last_error: None,
            suspended: false,
            health: Health::Ok,
        })
    }

    pub fn profile(&self) -> &RgbProfile {
        &self.profile
    }

    /// Replace the profile (from the panel or the wizard). Forces the next
    /// pass to rewrite every output.
    pub fn set_profile(&mut self, profile: RgbProfile) {
        self.profile = profile;
        self.invalidate();
    }

    /// Forget what is on the wire, so the next pass writes everything again.
    pub fn invalidate(&mut self) {
        self.last = Default::default();
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Is the controller handle held by this process right now?
    pub fn holds_device(&self) -> bool {
        self.ctrl.is_some()
    }

    /// Hand the lights to the calibration tool (`yielded = true`) or take them
    /// back (`false`), with the sentinel file as the *single source of truth*.
    ///
    /// Dropping the handle alone is not enough: the render tick re-takes the
    /// device whenever it sees no handle and no sentinel, so a bare handle
    /// drop gets undone within one tick. Here the sentinel is created *before*
    /// the handle is dropped (and deleted on the way back), so a tick that
    /// races this call always observes a consistent world: sentinel present →
    /// never re-take; sentinel gone → taking back is intended.
    ///
    /// The io errors are returned so the caller can surface a real failure
    /// (e.g. read-only directory) instead of a silently ignored handover.
    pub fn set_yielded(&mut self, yielded: bool, sentinel: &std::path::Path) -> std::io::Result<()> {
        if yielded {
            std::fs::write(sentinel, b"")?;
            self.ctrl = None;
            self.invalidate();
        } else {
            // already absent is already the state we want
            if let Err(e) = std::fs::remove_file(sentinel) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(e);
                }
            }
            // Do not re-open the handle here: if the engine is suspended (lights
            // handed back to the board) or the breaker tripped, taking the
            // device back would undo that decision and seize the WinUSB handle
            // that calibration may still be using. `take_device` enforces the
            // same guard and is called by the render tick or explicit resume.
        }
        Ok(())
    }

    /// Hand the controller to another process (the calibration tool): drop the
    /// handle only. The colours stay on the wire.
    ///
    /// Prefer [`RgbEngine::set_yielded`], which also maintains the sentinel
    /// file the render loop checks — this method alone gets undone by the next
    /// tick unless the caller manages that file itself.
    pub fn yield_device(&mut self) {
        self.ctrl = None;
        self.invalidate();
    }

    /// Take the controller back after calibration.
    ///
    /// Refuses while the engine is suspended (lights handed back to the board)
    /// or hard-down (circuit breaker tripped): both states mean "do not write"
    /// by explicit decision, and silently re-opening the handle would undo
    /// them a tick later.
    pub fn take_device(&mut self) -> Result<(), String> {
        if self.suspended {
            return Err(i18n::tr("灯已交还给系统（挂起中）：先 resume() 才能重新接管").to_string());
        }
        if self.health == Health::HardDown {
            return Err(i18n::tr("连续写入失败已熔断：设备疑似离线，先 recover() 再重试").to_string());
        }
        if self.ctrl.is_none() {
            self.ctrl = Some(
                controller::Controller::open().map_err(|e| e.to_string())?,
            );
        }
        // whatever the tool wrote is unknown: rewrite everything
        self.invalidate();
        Ok(())
    }

    /// Lights handed back to the board: nothing is written until [`RgbEngine::resume`].
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Did the write path trip its circuit breaker (device assumed gone)?
    pub fn is_failed_hard(&self) -> bool {
        self.health == Health::HardDown
    }

    /// The last write error, if any. Same text the panel shows.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Clear the failure circuit breaker so the next render tick retries the
    /// device. The handle (dropped when the breaker tripped) is re-opened by
    /// that tick's take-back, not here.
    pub fn recover(&mut self) {
        self.health = Health::Ok;
        self.last_error = None;
        self.invalidate();
    }

    /// Stop writing and let go of the device without touching the wire: the
    /// controller keeps showing the last frame it was sent. [`RgbEngine::release`]
    /// is the full hand-back (black frame + mode register + this); this only
    /// parks the engine.
    pub fn suspend(&mut self) {
        self.ctrl = None;
        self.suspended = true;
        self.invalidate();
    }

    /// Undo [`RgbEngine::suspend`]: the next render tick re-takes the device
    /// and resumes the profile from scratch (the wire may have changed while
    /// we were away).
    pub fn resume(&mut self) {
        self.suspended = false;
        self.invalidate();
    }

    /// One render pass. Returns how many outputs were written (0 = nothing
    /// changed, which is the steady state of every non-animated strategy).
    pub fn apply(&mut self, inputs: &Inputs, now: Instant) -> Result<usize, String> {
        // Explicit "hands off" states short-circuit before anything is written:
        // suspended = the board owns the lights; HardDown = the device looks
        // gone and retrying every tick would only hammer the wire and rewrite
        // last_error (see `health_step`).
        if self.suspended {
            return Ok(0);
        }
        if self.health == Health::HardDown {
            return Ok(0);
        }

        // 1. render every output that has at least one segment we own
        let (frames, missing) = build_frames(&self.profile, inputs, self.pulse, now);
        self.missing = missing;
        if let Some((_, until)) = self.pulse {
            if now >= until {
                self.pulse = None;
            }
        }

        // 2. write only the outputs whose bytes changed
        if self.paused {
            return Ok(0);
        }
        let mut wrote = 0;
        let ctrl = match self.ctrl.as_mut() {
            Some(c) => c,
            None => return Ok(0), // controller handed to the calibration tool
        };
        for (o, frame) in frames.iter().enumerate() {
            if frame.is_empty() {
                continue; // nothing of ours on this output
            }
            if self.last[o].as_ref() == Some(frame) {
                continue; // unchanged since the last write: no traffic at all
            }
            match ctrl.write_leds(&OUTPUTS[o], frame) {
                Ok(()) => {
                    self.last[o] = Some(frame.clone());
                    self.writes += 1;
                    wrote += 1;
                }
                Err(e) => {
                    // A failed write drops the cache so the next pass retries
                    // from scratch instead of believing the wire is current.
                    self.last[o] = None;
                    let msg = i18n::trf(
                        "{} 写入失败（Win32 {}）",
                        &[&i18n::tr(OUTPUTS[o].name), &e],
                    );
                    self.last_error = Some(msg.clone());
                    self.health = health_step(self.health, true);
                    if self.health == Health::HardDown {
                        // stop owning the device: holding the handle changes
                        // nothing while every transfer fails, and letting go
                        // means a later `recover` + take-back starts clean
                        self.ctrl = None;
                    }
                    return Err(msg);
                }
            }
        }
        self.health = health_step(self.health, false);
        Ok(wrote)
    }

    /// Read an output's buffer back (diagnostics / calibration).
    pub fn read_output(&self, output: usize) -> Result<Vec<[u8; 3]>, String> {
        let out = OUTPUTS
            .get(output)
            .ok_or_else(|| i18n::trf("输出 {} 不存在", &[&output]))?;
        self.ctrl
            .as_ref()
            .ok_or_else(|| i18n::tr("控制器已让给校准工具").to_string())?
            .read_leds(out, out.leds)
            .map_err(|e| i18n::trf("读取 {} 失败（Win32 {}）", &[&i18n::tr(out.name), &e]))
    }

    /// Status register dump (diagnostics).
    pub fn status(&mut self) -> String {
        match self.ctrl.as_mut() {
            Some(c) => c.status(),
            None => i18n::tr("控制器已让给校准工具").to_string(),
        }
    }

    /// Hand the lights back to the board, completely: one all-black frame per
    /// output (the known-safe part — the chain is visibly dark after it), then
    /// the mode-register handover write (untested — see
    /// [`controller::Controller::release`]), then the handle is *closed* so
    /// other light software can open the device, and the engine suspends
    /// itself until [`RgbEngine::resume`]. Without the suspend the next tick
    /// would rewrite everything and take the lights straight back.
    ///
    /// Without a handle (already yielded / hard-down) nothing can be written;
    /// the engine still parks itself, which is what the caller asked for.
    pub fn release(&mut self) -> Result<(), String> {
        if let Some(ctrl) = self.ctrl.as_mut() {
            ctrl.release()
                .map_err(|e| i18n::trf("还灯给系统失败（Win32 {}）", &[&e]))?;
        }
        self.suspend();
        Ok(())
    }

    /// Exit behaviour: `keep` leaves the last colours on the wire (the
    /// controller holds them), otherwise the lights go back to the board.
    pub fn shutdown(&mut self) {
        if !self.profile.keep_on_exit {
            let _ = self.release();
        }
    }
}

/// The pure part of one render pass: profile + inputs → per-output frames
/// (empty = nothing of ours on that output) plus the names of segments whose
/// sensor keys did not resolve. Split out of [`RgbEngine::apply`] so the
/// segment-bounds rules are unit-testable without hardware.
fn build_frames(
    profile: &RgbProfile,
    inputs: &Inputs,
    pulse: Pulse,
    now: Instant,
) -> ([Vec<[u8; 3]>; OUTPUTS.len()], Vec<String>) {
    let mut frames: [Vec<[u8; 3]>; OUTPUTS.len()] =
        [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut missing = Vec::new();
    for (idx, seg) in profile.segments.iter().enumerate() {
        if seg.output >= OUTPUTS.len() {
            continue;
        }
        // A pulsed Off segment must still be drawn: skipping it whole used to
        // make the 识别 button do nothing on unlit segments.
        let pulsing = matches!(pulse, Some((who, until)) if who == idx && now < until);
        if matches!(seg.strategy, Strategy::Off) && !pulsing {
            continue;
        }
        let out = OUTPUTS[seg.output];
        let (mut colors, miss) = effects::render(seg, inputs, &profile.style);
        if miss != Missing::None {
            missing.push(seg.name.clone());
        }
        // the 识别 flash overrides whatever the strategy produced
        if pulsing {
            colors = vec![[255, 255, 255]; colors.len()];
        }
        let start = seg.first_led as usize;
        // A segment starting past the end of the chain (hand-edited profile)
        // is skipped *whole*: letting it extend the frame would write a
        // full-length black frame on commit and blank the entire chain.
        if start >= out.leds {
            continue;
        }
        let frame = &mut frames[seg.output];
        // a segment reaching past the chain end is clipped to the chain end
        let need = (start + colors.len()).min(out.leds);
        if frame.len() < need {
            frame.resize(need, [0, 0, 0]);
        }
        for (i, c) in colors.into_iter().enumerate() {
            if start + i < out.leds {
                frame[start + i] = c;
            }
        }
    }
    (frames, missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn profile_with(segments: Vec<Segment>) -> RgbProfile {
        let mut p = RgbProfile::uncalibrated_identify();
        p.segments = segments;
        p
    }

    fn static_seg(name: &str, output: usize, first_led: u16, leds: u16, color: [u8; 3]) -> Segment {
        let mut s = Segment::new(name, output, leds);
        s.first_led = first_led;
        s.strategy = Strategy::Static { color };
        s
    }

    #[test]
    fn breaker_trips_after_the_failure_limit_and_stays_tripped() {
        let mut h = Health::Ok;
        for _ in 0..(FAILURE_LIMIT - 1) {
            h = health_step(h, true);
        }
        assert_eq!(h, Health::Failing(FAILURE_LIMIT - 1), "still retrying below the limit");
        h = health_step(h, true);
        assert_eq!(h, Health::HardDown);
        // tripped stays tripped through failure *and* success — only
        // RgbEngine::recover clears it, so a stray good frame cannot un-trip
        assert_eq!(health_step(h, true), Health::HardDown);
        assert_eq!(health_step(h, false), Health::HardDown);
    }

    #[test]
    fn breaker_resets_on_a_clean_pass_before_tripping() {
        let mut h = Health::Ok;
        h = health_step(h, true);
        h = health_step(h, true);
        h = health_step(h, false);
        assert_eq!(h, Health::Ok);
        h = health_step(h, true);
        assert_eq!(h, Health::Failing(1), "streak counts consecutive failures only");
    }

    #[test]
    fn segment_past_the_chain_end_is_skipped_whole() {
        // first_led beyond the buffer: must not extend the frame to a
        // full-length black frame, which the commit would push to the chain
        let p = profile_with(vec![static_seg("off-chain", 0, 200, 8, [255, 0, 0])]);
        let (frames, _) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert!(frames[0].is_empty(), "nothing at all may be written for this output");
    }

    #[test]
    fn segment_crossing_the_chain_end_is_clipped() {
        let p = profile_with(vec![static_seg("tail", 0, 126, 8, [0, 255, 0])]);
        let (frames, _) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert_eq!(frames[0].len(), 128, "clipped to the chain end");
        assert_eq!(frames[0][126], [0, 255, 0]);
        assert_eq!(frames[0][127], [0, 255, 0]);
    }

    #[test]
    fn segment_places_colours_at_its_offset() {
        let p = profile_with(vec![static_seg("mid", 0, 4, 2, [9, 8, 7])]);
        let (frames, _) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert_eq!(frames[0].len(), 6);
        assert_eq!(frames[0][4], [9, 8, 7]);
        assert_eq!(frames[0][5], [9, 8, 7]);
        assert_eq!(frames[0][0], [0, 0, 0], "before the segment stays black");
    }

    #[test]
    fn two_segments_merge_into_one_frame() {
        let p = profile_with(vec![
            static_seg("head", 0, 0, 2, [255, 0, 0]),
            static_seg("tail", 0, 4, 2, [0, 0, 255]),
        ]);
        let (frames, _) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert_eq!(frames[0].len(), 6);
        assert_eq!(&frames[0][0..2], &[[255, 0, 0]; 2]);
        assert_eq!(&frames[0][4..6], &[[0, 0, 255]; 2]);
        // untouched middle stays black rather than shifting positions
        assert_eq!(&frames[0][2..4], &[[0, 0, 0]; 2]);
    }

    #[test]
    fn an_off_segment_still_flashes_when_identified() {
        let p = profile_with(vec![static_seg("unlit", 0, 2, 4, [0, 0, 0])]);
        let until = Instant::now() + Duration::from_secs(3);
        let (frames, _) = build_frames(&p, &Inputs::default(), Some((0, until)), Instant::now());
        assert_eq!(&frames[0][2..6], &[[255, 255, 255]; 4]);
        // without the pulse, an Off segment contributes only its cold colour
        let (frames, _) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert_eq!(&frames[0][2..6], &[[0, 0, 0]; 4]);
    }

    #[test]
    fn missing_sensor_names_are_reported_for_the_panel() {
        let mut s = static_seg("cpu", 0, 0, 2, [1, 2, 3]);
        s.strategy = Strategy::TempColor {
            source: "PECI_0 (CPU)".into(),
            cold: [0, 0, 255],
            warm: [255, 0, 0],
            t_cold: 30.0,
            t_warm: 70.0,
        };
        let p = profile_with(vec![s]);
        let (_, missing) = build_frames(&p, &Inputs::default(), None, Instant::now());
        assert_eq!(missing, vec!["cpu".to_string()]);
    }
}
