//! Fan curve + persistent configuration model (serde JSON).

use serde::{Deserialize, Serialize};

use crate::i18n;

/// Location of the live config: next to the executable, independent of the
/// working directory the process happened to start with (a CWD-relative path
/// let two diverging fantune.json copies exist — the UI edited one, the repo
/// template was the other).
///
/// Sidecars written next to it: `fantune.json.bak` (previous revision),
/// `fantune.json.corrupt` (a file that failed to parse), `fantune-originals.json`
/// (the BIOS fan registers captured before the first override, see `nct.rs`).
pub fn config_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("fantune.json")))
        .unwrap_or_else(|| std::path::PathBuf::from("fantune.json"))
}

/// Read only the `language` field before the full [`AppConfig::load`]. A load
/// warning is built while loading, so the UI needs the configured language
/// first to emit that warning in the right language. Anything unreadable or
/// unrecognised yields `""` (follow the system UI language).
pub fn peek_language_code() -> String {
    let path = config_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("language")
                .and_then(|l| l.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug)]
pub enum FanMode {
    /// BIOS automatic control (we stop writing and restore saved mode).
    Auto,
    /// Fixed duty cycle percentage.
    Manual,
    /// Temperature-following curve.
    Curve,
    /// Closed-loop thermostat: hold the temperature inside
    /// `[budget_c - hysteresis_c, budget_c]` with the least duty that keeps it
    /// there. The duty moves only when the temperature leaves that band, so a
    /// temperature inside the budget is free (and silent). `budget_c` = 0
    /// means "not configured" and falls back to curve behaviour.
    Budget,
}

/// How several temperature sources of one channel are combined.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceCombine {
    /// Hottest reading wins (safest for cooling).
    #[default]
    Max,
    /// Mean of the sources that resolved this tick.
    Avg,
}

/// Global control profile — how computed duties reach the fans.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "snake_case")]
pub enum FanProfile {
    /// Every channel does its own thing (curve / manual / auto).
    #[default]
    Standard,
    /// Gaming: curves are evaluated as if it were `gaming_temp_offset` °C
    /// warmer — the ramp engages earlier when heat soaks in, while the low end
    /// of the curve (idle) stays exactly as quiet as Standard.
    Gaming,
    /// Server: curves still follow temperatures, but the response-rate
    /// parameters are pinned to very stable values (ramp ≤ 3 %/s, hysteresis
    /// ≥ 3 °C, EMA ≤ 0.25, user values win when more conservative) — the duty
    /// can barely move per tick and never oscillates. A per-channel guard
    /// forces 100% while the channel's own hottest source reads at or above
    /// `server_guard_c` (released 5 °C below).
    Server,
}

/// serde default for `gaming_temp_offset`.
fn default_gaming_offset() -> f32 {
    5.0
}
/// serde default for `server_guard_c`.
fn default_server_guard() -> f32 {
    85.0
}

/// serde default for `ui_scale`: 1.0 — the zoom multiplies the OS DPI, so 1.0
/// means "the size Windows chose". It used to default to 1.2, which on a 175 %
/// display produced 210 % type and a logical canvas too small for the stage
/// (the layout fell back to the cramped narrow mode); a user who wants larger
/// text still has 1.2 / 1.4 / ... in the Appearance view.
fn default_ui_scale() -> f32 {
    1.0
}

/// serde default for `ema_alpha`: 1.0 = no filtering.
fn default_ema_alpha() -> f32 {
    1.0
}

/// `v` when it is finite and inside `lo..=hi`, the nearest bound when it is
/// only out of range, and `fallback` when it is NaN or infinite (which is
/// also "out of range" for every use here, but clamping a NaN yields a NaN).
fn clamp_finite(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

/// Which ring-0 backend to drive the chip with.
///
/// WinRing0 is roughly three times cheaper per port operation (a native IOCTL
/// against PawnIO's interpreted module), but it is the driver Windows
/// blocklists and Defender flags — and it needs a kernel service of ours.
/// PawnIO is the durable path. `Auto` picks by what is installed.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum DriverBackend {
    /// PawnIO when it is installed and its modules load, else WinRing0.
    ///
    /// It used to be the other way round whenever Windows was not *forcing*
    /// the blocklist, and on the machine this was written on that meant a
    /// hundred-odd failed `StartService` calls per session before every start
    /// landed on PawnIO anyway. A blocklist that is off today is not a
    /// promise, and Defender flags the driver either way.
    #[default]
    Auto,
    /// Force WinRing0 first (falls back to PawnIO if it will not load).
    Winring0,
    /// Force PawnIO first (falls back to WinRing0 if it is not installed).
    Pawnio,
}

/// Process-wide lock on every fan write. Set once at start-up when the machine
/// is a laptop and the user has not opted in (see
/// [`AppConfig::allow_laptop_fan_control`]).
///
/// On a laptop the fan is usually the embedded controller's job — one or two
/// fans for CPU and GPU alike, on a vendor-specific curve — and a wrong PWM
/// register is a cooked CPU with no second fan to cover for it. `enabled` is
/// already the one contract every write path honours, so the lock borrows it
/// ([`FanChannelConfig::managed`]) instead of adding a second gate that a new
/// write path could forget to consult.
static FAN_CONTROL_LOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Lock or unlock every fan write; see [`FAN_CONTROL_LOCKED`].
pub fn set_fan_control_lockout(locked: bool) {
    FAN_CONTROL_LOCKED.store(locked, std::sync::atomic::Ordering::Relaxed);
}

/// Apply the laptop rule for this process: lock every fan write when the
/// machine is portable and the config has not opted in. Call after every
/// load — the daemon reloads its config while it runs. The chassis does not
/// change while the process lives, so the SMBIOS read happens once.
pub fn apply_laptop_lockout(cfg: &AppConfig) {
    static PORTABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let portable = *PORTABLE.get_or_init(|| crate::smbios::read().is_portable());
    set_fan_control_lockout(portable && !cfg.allow_laptop_fan_control);
}

/// Whether fan writes are currently locked out; see [`FAN_CONTROL_LOCKED`].
pub fn fan_control_locked() -> bool {
    FAN_CONTROL_LOCKED.load(std::sync::atomic::Ordering::Relaxed)
}

/// `managed()` as a pure function of its two inputs, so the rule can be
/// tested without flipping the process-wide flag under other tests' feet.
pub(crate) fn managed_if(enabled: bool, locked: bool) -> bool {
    enabled && !locked
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct FanChannelConfig {
    pub enabled: bool,
    pub name: String,
    /// Human-facing name shown by the UI; empty = fall back to `name`.
    /// `#[serde(default)]` keeps pre-label fantune.json files loadable.
    #[serde(default)]
    pub label: String,
    pub mode: FanMode,
    /// manual duty % when mode == Manual
    pub manual_duty: f32,
    /// temp source key: "nct:PECI_0 (CPU)" | "nvme:0" ...
    pub source: String,
    /// (temp C, duty %) pairs, sorted by temp
    pub points: Vec<[f32; 2]>,
    /// extra temperature sources; empty = the legacy `source` is used alone
    #[serde(default)]
    pub sources: Vec<String>,
    /// how `sources` combine when more than one resolves
    #[serde(default)]
    pub combine: SourceCombine,
    /// `FanMode::Budget`: the temperature ceiling the loop holds. The band
    /// `[budget_c - hysteresis_c, budget_c]` is "good enough" — inside it the
    /// duty holds still. 0 (the serde default) means not configured: the
    /// engine falls back to the curve instead of stopping the fan.
    #[serde(default)]
    pub budget_c: f32,
    /// hysteresis deadband in °C (0 = off). In budget mode this is the width
    /// of the hold band below `budget_c`.
    #[serde(default)]
    pub hysteresis_c: f32,
    /// max duty rise per second (0 = unlimited)
    #[serde(default)]
    pub ramp_up_pct_s: f32,
    /// max duty fall per second (0 = unlimited)
    #[serde(default)]
    pub ramp_down_pct_s: f32,
    /// EMA smoothing factor 0..=1 (1 = no filtering)
    #[serde(default = "default_ema_alpha")]
    pub ema_alpha: f32,
    /// kick the fan to 100% briefly when starting from a standstill
    #[serde(default)]
    pub spin_up: bool,
    /// Hands off for the one-click overrides (full speed / quiet) and for the
    /// safe-duty fallback: only this channel's own curve/manual setting writes
    /// it. For parts that must not be slowed down or stopped on a whim — pumps,
    /// above all. (`enabled: false` is the stronger form: nothing writes it.)
    #[serde(default)]
    pub protected: bool,
}

impl FanChannelConfig {
    /// May the controller write this channel at all? `enabled: false` means the
    /// channel is left entirely to the BIOS — no curve, no manual duty, no
    /// override. The laptop lock-out ([`FAN_CONTROL_LOCKED`]) reads as "not
    /// enabled" on every channel at once.
    pub fn managed(&self) -> bool {
        managed_if(self.enabled, fan_control_locked())
    }

    /// Must the one-click overrides and the safe-duty fallback leave it alone?
    pub fn hands_off(&self) -> bool {
        !self.enabled || self.protected
    }
}

impl Default for FanChannelConfig {
    fn default() -> Self {
        FanChannelConfig {
            enabled: false,
            name: "Fan".into(),
            label: String::new(),
            mode: FanMode::Auto,
            manual_duty: 50.0,
            source: "nct:PECI_0 (CPU)".into(),
            points: vec![[40.0, 40.0], [70.0, 100.0]],
            sources: Vec::new(),
            combine: SourceCombine::Max,
            budget_c: 0.0,
            hysteresis_c: 0.0,
            ramp_up_pct_s: 0.0,
            ramp_down_pct_s: 0.0,
            ema_alpha: 1.0,
            spin_up: false,
            protected: false,
        }
    }
}

/// serde default for the on/off switches that start out on.
fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct AppConfig {
    pub channels: Vec<FanChannelConfig>,
    /// daemon loop interval in milliseconds
    pub interval_ms: u64,
    /// ring-0 backend preference; `auto` picks what is installed (see [`DriverBackend`])
    #[serde(default)]
    pub backend: DriverBackend,
    /// active control profile (standard / gaming / server)
    #[serde(default)]
    pub profile: FanProfile,
    /// Gaming: evaluate every curve as if it were this many °C warmer
    /// (earlier ramp-up; the idle end of the curve stays untouched)
    #[serde(default = "default_gaming_offset")]
    pub gaming_temp_offset: f32,
    /// Server: per-channel thermal guard threshold °C (0 = off)
    #[serde(default = "default_server_guard")]
    pub server_guard_c: f32,
    /// UI palette id, e.g. `"archive-dark"` / `"front-light"`. Purely
    /// cosmetic: empty or unrecognised means "use the built-in default", so a
    /// stale or hand-edited value can never keep the window from opening.
    #[serde(default)]
    pub ui_theme: String,
    /// Global UI zoom applied on top of the OS DPI factor (1.0 = no extra
    /// zoom). Purely cosmetic and clamped at the application site.
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    /// UI language: `""` follows the system UI language, `"zh"` / `"en"` force
    /// one. Like the palette, an unknown value means "use the default".
    #[serde(default)]
    pub language: String,
    /// Rendering backend for the window: `""` tries them in order and keeps
    /// the first that comes up, `"wgpu"` (DirectX / Vulkan) and `"glow"`
    /// (OpenGL) force one. An OpenGL 2.0 context is not available on every
    /// display stack — remote desktop sessions, old integrated graphics,
    /// virtual machines — and that used to be the only renderer.
    #[serde(default)]
    pub renderer: String,
    /// Show the *estimated* half of the power readout (RAM, drives, board).
    /// What is measured — CPU package, GPU — is always shown.
    #[serde(default = "default_true")]
    pub show_power_estimates: bool,
    /// Drive the fans on a laptop. Off by default: see [`FAN_CONTROL_LOCKED`].
    #[serde(default)]
    pub allow_laptop_fan_control: bool,
    /// false until the user dismissed the first-run capability report.
    #[serde(default)]
    pub first_run_done: bool,
}

impl Default for AppConfig {
    /// The machine-neutral seven-channel layout — never an empty channel
    /// list, which a derived default produced and which panicked the curve
    /// editor the first time a poisoned lock made a caller fall back to it.
    fn default() -> Self {
        AppConfig::default_with_7()
    }
}

impl AppConfig {
    /// Load the live config.
    ///
    /// Returns `(config, warning)`. A file that exists but does not parse is
    /// moved aside as `fantune.json.corrupt` — never silently overwritten — and
    /// the last good `fantune.json.bak` is used when it parses. The curves are
    /// the one thing in this project that cannot be re-derived, so a corrupt
    /// file must not end in a silent revert to defaults.
    pub fn load() -> (AppConfig, Option<String>) {
        let path = config_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            // No main file — usually a fresh install. If a previous failure
            // renamed it away and no save has rebuilt it since, the last good
            // backup must keep being used: a silent revert to defaults would
            // drop curves that cannot be re-derived.
            Err(e) => {
                let bak = path.with_extension("json.bak");
                if let Ok(s) = std::fs::read_to_string(&bak) {
                    if let Ok(cfg) = serde_json::from_str::<AppConfig>(&s) {
                        return (
                            cfg.sanitized(),
                            Some(i18n::trf(
                                "主配置文件缺失\n\n已改用上一版备份：{}\n请尽快保存一次配置以重建主文件",
                                &[&bak.display()],
                            )),
                        );
                    }
                    // The backup is no good either: say so. A silent revert to
                    // defaults would look exactly like a healthy first run, and
                    // the next save would then overwrite the only copy of the
                    // user's curves with the defaults.
                    return (
                        AppConfig::default_with_7(),
                        Some(i18n::trf(
                            "主配置文件缺失，且备份 {} 也无法使用（{}）\n\n本次使用默认配置；退出时会用它覆盖主文件，如需找回旧曲线请先备份该文件",
                            &[&bak.display(), &format!("{e:?}")],
                        )),
                    );
                }
                return (AppConfig::default_with_7(), None);
            }
        };
        match serde_json::from_str::<AppConfig>(&text) {
            Ok(cfg) => (cfg.sanitized(), None),
            Err(e) => {
                let corrupt = path.with_extension("json.corrupt");
                let _ = std::fs::rename(&path, &corrupt);
                let bak = path.with_extension("json.bak");
                if let Ok(s) = std::fs::read_to_string(&bak) {
                    if let Ok(cfg) = serde_json::from_str::<AppConfig>(&s) {
                        return (
                            cfg.sanitized(),
                            Some(i18n::trf(
                                "配置文件解析失败（{}）\n\n已改用上一版备份：{}\n损坏的文件保留为：{}",
                                &[&e, &bak.display(), &corrupt.display()],
                            )),
                        );
                    }
                }
                (
                    AppConfig::default_with_7(),
                    Some(i18n::trf(
                        "配置文件解析失败（{}）\n\n损坏的文件已保留为：{}\n本次使用默认配置",
                        &[&e, &corrupt.display()],
                    )),
                )
            }
        }
    }

    /// [`Self::sanitize`] as a free-standing transform, for `load`.
    fn sanitized(mut self) -> AppConfig {
        self.sanitize();
        self
    }

    /// Clamp everything a hand edit can break, in place.
    ///
    /// A config that parses can still be unusable: `"channels": []`, a duty of
    /// `NaN` (JSON has no NaN, but a `1e39` parses to infinity), a curve whose
    /// points are out of order. The curve editor indexed straight into an
    /// empty channel list and panicked; the engine followed a `NaN` source to
    /// a standstill. The file is left alone — the fix lives in memory until
    /// the next save.
    pub fn sanitize(&mut self) {
        while self.channels.len() < crate::nct::FAN_COUNT {
            let mut c = FanChannelConfig::default();
            c.name = format!("Fan #{}", self.channels.len());
            c.enabled = false;
            self.channels.push(c);
        }
        self.channels.truncate(crate::nct::FAN_COUNT);
        self.interval_ms = self.interval_ms.clamp(500, 10_000);
        self.gaming_temp_offset = clamp_finite(self.gaming_temp_offset, 0.0, 20.0, default_gaming_offset());
        self.server_guard_c = clamp_finite(self.server_guard_c, 0.0, 110.0, default_server_guard());
        self.ui_scale = clamp_finite(self.ui_scale, 0.6, 2.5, default_ui_scale());
        for c in &mut self.channels {
            c.manual_duty = clamp_finite(c.manual_duty, 0.0, 100.0, 50.0);
            c.budget_c = clamp_finite(c.budget_c, 0.0, 110.0, 0.0);
            c.hysteresis_c = clamp_finite(c.hysteresis_c, 0.0, 20.0, 0.0);
            c.ramp_up_pct_s = clamp_finite(c.ramp_up_pct_s, 0.0, 1000.0, 0.0);
            c.ramp_down_pct_s = clamp_finite(c.ramp_down_pct_s, 0.0, 1000.0, 0.0);
            c.ema_alpha = clamp_finite(c.ema_alpha, 0.01, 1.0, default_ema_alpha());
            // Curves: drop what does not evaluate, sort by temperature, and
            // where two points share a temperature keep the earlier one.
            let mut pts: Vec<[f32; 2]> = Vec::with_capacity(c.points.len());
            for mut p in std::mem::take(&mut c.points) {
                if !p[0].is_finite() || !p[1].is_finite() {
                    continue;
                }
                p[0] = p[0].clamp(-20.0, 150.0);
                p[1] = p[1].clamp(0.0, 100.0);
                pts.push(p);
            }
            pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
            pts.dedup_by(|b, a| (a[0] - b[0]).abs() < 0.01);
            if pts.len() < 2 {
                pts = vec![[40.0, 40.0], [70.0, 100.0]];
            }
            c.points = pts;
        }
    }

    pub fn default_with_7() -> AppConfig {
        let mut channels = Vec::new();
        for i in 0..crate::nct::FAN_COUNT {
            let mut c = FanChannelConfig::default();
            c.name = format!("Fan #{i}");
            // A fresh install must be able to switch a channel to Curve/Manual
            // without first hunting for an `enabled` flag — Auto mode writes
            // nothing anyway, so this changes no behaviour, only the trap.
            c.enabled = true;
            channels.push(c);
        }
        AppConfig {
            channels,
            interval_ms: 2000,
            backend: DriverBackend::Auto,
            profile: FanProfile::Standard,
            gaming_temp_offset: default_gaming_offset(),
            server_guard_c: default_server_guard(),
            ui_theme: String::new(),
            ui_scale: default_ui_scale(),
            language: String::new(),
            renderer: String::new(),
            show_power_estimates: true,
            allow_laptop_fan_control: false,
            first_run_done: false,
        }
    }

    /// Write the config atomically (temp file + replace) and keep the previous
    /// revision as `fantune.json.bak`, so a crash or a power cut mid-write can
    /// never leave a half-written file behind.
    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.new");
        std::fs::write(&tmp, text)
            .map_err(|e| i18n::trf("写入 {} 失败：{}", &[&tmp.display(), &e]))?;
        if path.exists() {
            let bak = path.with_extension("json.bak");
            std::fs::copy(&path, &bak).map_err(|e| {
                i18n::trf("备份 {} 到 {} 失败：{}（已保留原配置，未覆盖）", &[
                    &path.display(),
                    &bak.display(),
                    &e,
                ])
            })?;
        }
        std::fs::rename(&tmp, &path)
            .map_err(|e| i18n::trf("替换 {} 失败：{}", &[&path.display(), &e]))
    }
}

/// Linear interpolation on sorted points; clamps at ends.
pub fn eval_curve(points: &[[f32; 2]], t: f32) -> f32 {
    if points.is_empty() {
        return 50.0;
    }
    if t <= points[0][0] {
        return points[0][1];
    }
    for w in points.windows(2) {
        let (t0, d0) = (w[0][0], w[0][1]);
        let (t1, d1) = (w[1][0], w[1][1]);
        if t <= t1 {
            if t1 - t0 < 0.01 {
                return d1;
            }
            let f = (t - t0) / (t1 - t0);
            return d0 + f * (d1 - d0);
        }
    }
    points[points.len() - 1][1]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `enabled` / `protected` decide what the one-click overrides and the
    /// safe-duty fallback are allowed to touch — the pump has to survive both
    /// 静音 and "the temperature sources are dead, blow".
    #[test]
    fn hands_off_covers_pumps_and_disabled_channels() {
        let mut c = FanChannelConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(c.managed());
        assert!(!c.hands_off(), "a normal channel follows the overrides");

        // protected: still driven by its own curve/manual setting, but no
        // one-click override and no safe-duty fallback
        c.protected = true;
        assert!(c.managed());
        assert!(c.hands_off());

        // enabled = false: nothing writes it at all, not even its own mode
        c.enabled = false;
        assert!(!c.managed());
        assert!(c.hands_off());
    }

    /// A fantune.json written before `label` / the algorithm fields existed must
    /// keep loading with the user's channels intact — `AppConfig::load` silently
    /// falls back to defaults on any deserialization error, and the GUI saves on
    /// exit, so a missing serde default would wipe the real config.
    #[test]
    fn legacy_config_loads_with_defaults() {
        let legacy = r#"{
            "interval_ms": 2000,
            "channels": [
              {
                "enabled": true,
                "name": "Fan #0 (机箱/冷排A)",
                "mode": "Curve",
                "manual_duty": 50.0,
                "source": "nvme:0",
                "points": [[42.0, 45.0], [62.0, 90.0]]
              }
            ]
        }"#;
        let cfg: AppConfig = serde_json::from_str(legacy).expect("legacy json must load");
        assert_eq!(cfg.channels.len(), 1);
        let c = &cfg.channels[0];
        assert!(matches!(c.mode, FanMode::Curve));
        assert_eq!(c.points, vec![[42.0, 45.0], [62.0, 90.0]]);
        assert_eq!(c.source, "nvme:0");
        // new fields fall back to their documented defaults
        assert!(c.label.is_empty());
        assert!(c.sources.is_empty());
        assert_eq!(c.combine, SourceCombine::Max);
        assert_eq!(c.budget_c, 0.0);
        assert_eq!(c.hysteresis_c, 0.0);
        assert_eq!(c.ramp_up_pct_s, 0.0);
        assert_eq!(c.ramp_down_pct_s, 0.0);
        assert_eq!(c.ema_alpha, 1.0);
        assert!(!c.spin_up);
        assert!(!c.protected);
        // global profile fields fall back to their documented defaults
        assert_eq!(cfg.profile, FanProfile::Standard);
        assert_eq!(cfg.gaming_temp_offset, 5.0);
        assert_eq!(cfg.server_guard_c, 85.0);
    }

    /// The shipped fantune.json is the machine-neutral default: every channel
    /// Auto and disabled, so a first run writes nothing at all. Someone else's
    /// curves and `nvme:N` indices must never ship as the default — a drive
    /// index that means one thing here means another on a different machine.
    ///
    /// It must also stay loadable by pre-label code (serde ignores unknown
    /// fields), and the labelled example must keep its labels.
    #[test]
    fn repo_config_keeps_labels_and_loads_as_legacy() {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct LegacyChannel {
            enabled: bool,
            name: String,
            mode: FanMode,
            manual_duty: f32,
            source: String,
            points: Vec<[f32; 2]>,
        }
        #[derive(Deserialize)]
        struct LegacyConfig {
            channels: Vec<LegacyChannel>,
        }

        let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/fantune.json"))
            .expect("repo fantune.json readable");
        let cfg: AppConfig = serde_json::from_str(&raw).expect("repo fantune.json parses");
        assert_eq!(cfg.channels.len(), 7);
        // safe by default: nothing is driven until the user asks for it
        assert!(
            cfg.channels.iter().all(|c| !c.enabled && matches!(c.mode, FanMode::Auto)),
            "the shipped config must not drive fans on someone else's machine"
        );
        // old code (no label/algorithm fields) still reads it
        let legacy: LegacyConfig =
            serde_json::from_str(&raw).expect("unknown fields are tolerated");
        assert_eq!(legacy.channels.len(), 7);

        // the labelled example keeps its labels and still parses
        let ex = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/fantune.example.json"
        ))
        .expect("example config readable");
        let ex_cfg: AppConfig = serde_json::from_str(&ex).expect("example parses");
        assert_eq!(ex_cfg.channels.len(), 7);
        assert_eq!(ex_cfg.channels[0].label, "机箱扇");
        assert_eq!(ex_cfg.channels[1].label, "280冷排");
        assert_eq!(ex_cfg.channels[5].label, "");
        assert!(ex_cfg.channels[2].label.is_empty());
    }

    /// The laptop lock-out is "every channel is `enabled: false`" — expressed
    /// through the one flag every write path already honours.
    #[test]
    fn the_lockout_reads_as_not_enabled() {
        assert!(managed_if(true, false), "an enabled channel is driven");
        assert!(!managed_if(true, true), "…until the lock is set");
        assert!(!managed_if(false, false), "…and never when disabled");
        assert!(!managed_if(false, true));
    }

    /// A config that parses can still be unusable. `sanitize` repairs it in
    /// memory and leaves the file alone.
    #[test]
    fn sanitize_repairs_a_hand_edited_config() {
        let raw = r#"{
            "interval_ms": 10,
            "ui_scale": 1e39,
            "channels": [
              { "enabled": true, "name": "Fan #0", "mode": "Curve", "manual_duty": 1e39,
                "source": "nct:PECI_0 (CPU)",
                "points": [[70.0, 100.0], [1e39, 10.0], [40.0, 45.0], [40.001, 48.0]] },
              { "enabled": true, "name": "Fan #1", "mode": "Manual", "manual_duty": 250.0,
                "source": "nct:PECI_0 (CPU)", "points": [[30.0, 0.0]], "ema_alpha": 0.0 }
            ]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(raw).expect("parses");
        cfg.sanitize();
        assert_eq!(cfg.channels.len(), 7, "the layout is always seven channels");
        assert!(!cfg.channels[2..].iter().any(|c| c.enabled), "padded channels drive nothing");
        assert_eq!(cfg.interval_ms, 500);
        assert!((cfg.ui_scale - default_ui_scale()).abs() < 1e-6, "an infinite zoom falls back");
        let c0 = &cfg.channels[0];
        assert!((c0.manual_duty - 50.0).abs() < 1e-6, "an infinite duty falls back");
        assert_eq!(
            c0.points,
            vec![[40.0, 45.0], [70.0, 100.0]],
            "sorted, the non-finite point dropped, the near-duplicate collapsed onto its earlier neighbour"
        );
        let c1 = &cfg.channels[1];
        assert_eq!(c1.manual_duty, 100.0);
        assert_eq!(c1.points, vec![[40.0, 40.0], [70.0, 100.0]], "a one-point curve cannot be evaluated");
        assert!((c1.ema_alpha - 0.01).abs() < 1e-6, "a zero alpha would freeze the smoothing");
    }

    /// `"channels": []` is the shortest config that crashed the curve editor.
    #[test]
    fn an_empty_channel_list_is_filled() {
        let mut cfg: AppConfig =
            serde_json::from_str(r#"{ "channels": [], "interval_ms": 2000 }"#).expect("parses");
        cfg.sanitize();
        assert_eq!(cfg.channels.len(), 7);
        assert_eq!(AppConfig::default().channels.len(), 7, "Default is never empty either");
    }

    /// Fields added after a config was written must not make it unloadable —
    /// the GUI saves on exit, so a failed load would overwrite the file.
    #[test]
    fn the_new_fields_have_defaults() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{ "channels": [{ "enabled": false, "name": "x", "mode": "Auto", "manual_duty": 50.0, "source": "nct:PECI_0 (CPU)", "points": [[40.0, 40.0], [70.0, 100.0]] }], "interval_ms": 2000 }"#,
        )
        .expect("parses");
        assert_eq!(cfg.language, "");
        assert_eq!(cfg.renderer, "");
        assert!(cfg.show_power_estimates);
        assert!(!cfg.allow_laptop_fan_control);
        assert!(!cfg.first_run_done);
    }
}
