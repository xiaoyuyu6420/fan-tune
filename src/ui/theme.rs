//! Design tokens and hand-drawn primitives — THERMAL CORE v2.
//!
//! One global palette invariant: **CORE_DARK**. There is no runtime palette
//! switcher and no light mode — the single white anchor, the <1% warning-colour
//! budget and the four-step surface ladder are properties of the whole program,
//! not of a selectable default.
//!
//! Visual hierarchy: a single ~72pt Light hero number in pure `#FFFFFF` plus one
//! 8px white drag handle; everything else is silver-grey on a 4-level dark
//! ladder with 1px hairlines, zero radius and no shadows. Orange/red are
//! strictly telemetry alarms (≥78°C / ≥88°C, or a failed source/write).
//!
//! Fonts: Geist Mono (SIL OFL 1.1, see `src/ui/fonts/OFL.txt`), four weights,
//! plus a system CJK fallback discovered at runtime. `egui` 0.29 `FontId` has
//! no weight field, so weight is always selected through [`Weight::font`].

use eframe::egui;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId, Pos2, Rangef, Rect, Rounding, Stroke, Vec2};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// ---------------------------------------------------------------- palette ---

/// Compact hex literal → `Color32` (`0xRRGGBB`), usable in `const` context.
const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// The one and only palette. Field names keep the historical token vocabulary
/// so call sites stay readable, but the values are frozen to CORE_DARK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tokens {
    /// page background / void — the deepest surface, and the main stage
    pub bg: Color32,
    /// left rail surface
    pub panel: Color32,
    /// raised/hover surface
    pub panel_hi: Color32,
    /// core panel surface
    pub case: Color32,
    /// inspector surface
    pub case_hi: Color32,
    /// inset well / chart background
    pub well: Color32,
    /// primary text
    pub fg: Color32,
    /// secondary text
    pub fg_soft: Color32,
    /// de-emphasised text
    pub muted: Color32,
    /// registration marks, tick labels
    pub mark: Color32,
    /// strong divider / guide
    pub line_dim: Color32,
    /// weak divider
    pub line_faint: Color32,
    /// 1 px structural hairline
    pub hair: Color32,
    /// core panel top-edge highlight
    pub highlight: Color32,
    /// silver-blue flow / active accent (never pure white)
    pub accent: Color32,
    /// bright silver for active underlines and secondary highlights
    pub silver: Color32,
    /// ink on top of a silver fill
    pub on_accent: Color32,
    /// alarm colour, <1% of screen area
    pub warn: Color32,
    /// critical alarm colour
    pub hot: Color32,
    /// radial glow centre inside the core
    pub core_glow: Color32,
    /// radial glow edge inside the core
    pub core_edge: Color32,
    /// the single high-contrast anchor (pure white on dark, ink on light)
    pub hero: Color32,
    /// light palettes flip egui's visuals and the glow maths
    pub dark: bool,
}

/// CORE_DARK — the global colour invariant.
pub const CORE_DARK: Tokens = Tokens {
    bg: hex(0x08090B),
    panel: hex(0x0D0F12),
    panel_hi: hex(0x222832),
    case: hex(0x12161B),
    case_hi: hex(0x171B21),
    well: hex(0x0A0C0F),
    fg: hex(0xF4F5F7),
    fg_soft: hex(0xB8BEC8),
    muted: hex(0x7C8491),
    mark: hex(0x5A616D),
    line_dim: hex(0x4A5563),
    line_faint: hex(0x2A3038),
    hair: hex(0x2A3038),
    highlight: hex(0x3B4450),
    accent: hex(0x8FA8C4),
    silver: hex(0xDCE4F0),
    on_accent: hex(0x08090B),
    warn: hex(0xFF7A01),
    hot: hex(0xFF4D3D),
    core_glow: hex(0x1E2733),
    core_edge: hex(0x0B0D10),
    hero: hex(0xFFFFFF),
    dark: true,
};

// ------------------------------------------------------------- themes ---

/// A selectable visual theme: id (persisted), display name, and its palette.
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub tokens: Tokens,
}

/// GRAPHITE — neutral instrument grey, no blue cast; one warm-white anchor.
pub const GRAPHITE: Tokens = Tokens {
    bg: hex(0x0A0A0B),
    panel: hex(0x111113),
    panel_hi: hex(0x1F1F22),
    case: hex(0x16161A),
    case_hi: hex(0x1B1B20),
    well: hex(0x0C0C0E),
    fg: hex(0xF2F2F2),
    fg_soft: hex(0xB4B4B6),
    muted: hex(0x7A7A7D),
    mark: hex(0x58585B),
    line_dim: hex(0x46464A),
    line_faint: hex(0x28282C),
    hair: hex(0x28282C),
    highlight: hex(0x3A3A3E),
    accent: hex(0xD8D8DA),
    silver: hex(0xF4F4F5),
    on_accent: hex(0x0A0A0B),
    warn: hex(0xFF8A2B),
    hot: hex(0xFF4A3D),
    core_glow: hex(0x262629),
    core_edge: hex(0x0C0C0E),
    hero: hex(0xFFFFFF),
    dark: true,
};

/// EMBER — warm charcoal with an amber accent: desk-instrument warmth.
pub const EMBER: Tokens = Tokens {
    bg: hex(0x0C0906),
    panel: hex(0x14100B),
    panel_hi: hex(0x2A2118),
    case: hex(0x1A150E),
    case_hi: hex(0x201A12),
    well: hex(0x0E0B07),
    fg: hex(0xF6EFE6),
    fg_soft: hex(0xC0B09C),
    muted: hex(0x8A7A66),
    mark: hex(0x635648),
    line_dim: hex(0x4A3D2F),
    line_faint: hex(0x2C2319),
    hair: hex(0x2C2319),
    highlight: hex(0x453726),
    accent: hex(0xE8A33D),
    silver: hex(0xF2D9B8),
    on_accent: hex(0x0C0906),
    warn: hex(0xFF9A2E),
    hot: hex(0xFF5A3C),
    core_glow: hex(0x33261A),
    core_edge: hex(0x0E0B07),
    hero: hex(0xFFF6EA),
    dark: true,
};

/// MINT — deep blue-black with a cool mint signal: the "AI tool" register.
pub const MINT: Tokens = Tokens {
    bg: hex(0x05080A),
    panel: hex(0x090F12),
    panel_hi: hex(0x15242A),
    case: hex(0x0C1519),
    case_hi: hex(0x101B20),
    well: hex(0x070D10),
    fg: hex(0xEDF7F6),
    fg_soft: hex(0xA8C4C1),
    muted: hex(0x6E8B88),
    mark: hex(0x4E6B68),
    line_dim: hex(0x33504E),
    line_faint: hex(0x1B2E2D),
    hair: hex(0x1B2E2D),
    highlight: hex(0x2B4A47),
    accent: hex(0x63E6C6),
    silver: hex(0xB8F5E6),
    on_accent: hex(0x05080A),
    warn: hex(0xFFB23A),
    hot: hex(0xFF5566),
    core_glow: hex(0x12332E),
    core_edge: hex(0x070D10),
    hero: hex(0xFFFFFF),
    dark: true,
};

/// PAPER — daylight theme: warm paper, ink text, one blue-grey signal.
pub const PAPER: Tokens = Tokens {
    bg: hex(0xF2EFE9),
    panel: hex(0xE9E5DD),
    panel_hi: hex(0xDDD8CE),
    case: hex(0xF7F5F0),
    case_hi: hex(0xEFEBE3),
    well: hex(0xE4DFD5),
    fg: hex(0x16181A),
    fg_soft: hex(0x3F4449),
    muted: hex(0x6B7176),
    mark: hex(0x8C9196),
    line_dim: hex(0x9AA0A5),
    line_faint: hex(0xC4C0B7),
    hair: hex(0xC4C0B7),
    highlight: hex(0xB9B4A9),
    accent: hex(0x2E5A78),
    silver: hex(0x1B2430),
    on_accent: hex(0xFFFFFF),
    warn: hex(0xC25A00),
    hot: hex(0xC02A1E),
    core_glow: hex(0xDFD9CC),
    core_edge: hex(0xEFEBE3),
    hero: hex(0x101214),
    dark: false,
};

/// Every theme the user can pick, in presentation order.
pub static THEMES: [Theme; 5] = [
    Theme { id: "core", name: "银蓝 · 仪器", tokens: CORE_DARK },
    Theme { id: "graphite", name: "石墨 · 中性", tokens: GRAPHITE },
    Theme { id: "ember", name: "炭火 · 暖调", tokens: EMBER },
    Theme { id: "mint", name: "青碧 · 冷光", tokens: MINT },
    Theme { id: "paper", name: "纸白 · 日光", tokens: PAPER },
];

static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// The active palette. Every draw call reads it, so a theme switch is
/// immediate — no restart, no cached colours.
#[inline]
pub fn t() -> Tokens {
    THEMES[ACTIVE.load(Ordering::Relaxed).min(THEMES.len() - 1)].tokens
}

/// Current theme id, for persisting in the config.
#[inline]
pub fn theme_id() -> &'static str {
    THEMES[ACTIVE.load(Ordering::Relaxed).min(THEMES.len() - 1)].id
}

/// Select a theme by id; unknown ids fall back to the first theme.
pub fn set_theme(id: &str) -> bool {
    let idx = THEMES.iter().position(|th| th.id == id).unwrap_or(0);
    let changed = idx != ACTIVE.load(Ordering::Relaxed);
    ACTIVE.store(idx, Ordering::Relaxed);
    changed
}

/// "Reduce motion" switch: freezes the flow field, impulse decay and view
/// fade so a background/tray window costs no animation work.
pub static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn reduce_motion() -> bool {
    REDUCE_MOTION.load(Ordering::Relaxed)
}

impl Tokens {
    /// Reading colour for a temperature. Healthy stays grey; orange enters at
    /// 78°C and red at 88°C — the alarm colour budget is <1% of the screen.
    pub fn temp_color(&self, t: f32) -> Color32 {
        if t >= 88.0 {
            self.hot
        } else if t >= 78.0 {
            self.warn
        } else if t >= 45.0 {
            self.fg
        } else {
            self.fg_soft
        }
    }

    /// Thermal ramp for the 270° load arc: slate → silver → warn → hot.
    pub fn thermal_ramp(&self, heat: f32) -> Color32 {
        let h = heat.clamp(0.0, 1.0);
        if h < 0.45 {
            Color32::lerp_to_gamma(&self.line_dim, self.silver, h / 0.45)
        } else if h < 0.78 {
            Color32::lerp_to_gamma(&self.silver, self.warn, (h - 0.45) / 0.33)
        } else {
            Color32::lerp_to_gamma(&self.warn, self.hot, (h - 0.78) / 0.22)
        }
    }

    /// Trace colour for CPU power in the power sparkline.
    pub fn power_color(&self) -> Color32 {
        self.fg
    }

    /// Trace colour for GPU power: quieter than the CPU trace.
    pub fn gpu_power_color(&self) -> Color32 {
        self.line_dim
    }
}

// ------------------------------------------------------------------ scale ---

/// Type scale. One ≥20pt element in the entire window: [`size::HERO`].
#[allow(dead_code)]
pub mod size {
    /// wide-tracked uppercase micro label
    pub const MICRO: f32 = 11.0;
    /// small label / secondary readout
    pub const LABEL: f32 = 11.5;
    /// body / primary action button
    pub const BODY: f32 = 13.5;
    /// primary sensor readout, channel name, view title
    pub const NUM: f32 = 16.5;
    /// the single hero readout (commanded duty)
    pub const HERO: f32 = 72.0;
    /// compact hero for narrow windows
    pub const HERO_SMALL: f32 = 56.0;
}

/// 8 dp spacing module.
#[allow(dead_code)]
pub mod space {
    pub const GUTTER: f32 = 24.0;
    pub const COL: f32 = 16.0;
    pub const UNIT: f32 = 8.0;
    pub const HALF: f32 = 4.0;
    pub const ROW: f32 = 22.0;
    pub const HAIR: f32 = 1.0;
    pub const HEADER: f32 = 48.0;
}

/// Extra letter spacing in points. CJK is damped by 0.45 in [`tracked`].
#[allow(dead_code)]
pub mod track {
    pub const MICRO: f32 = 1.2;
    pub const LABEL: f32 = 1.3;
    pub const TITLE: f32 = 0.3;
    pub const HERO: f32 = -1.0;
    pub const WORDMARK: f32 = -0.3;
}

// ------------------------------------------------------------------ fonts ---

pub const FAMILY_LIGHT: &str = "geist-light";
pub const FAMILY_REG: &str = "geist";
pub const FAMILY_MED: &str = "geist-medium";
pub const FAMILY_SEMI: &str = "geist-semibold";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Light,
    Regular,
    Medium,
    SemiBold,
}

impl Weight {
    pub fn family(self) -> FontFamily {
        let name = match self {
            Weight::Light => FAMILY_LIGHT,
            Weight::Regular => FAMILY_REG,
            Weight::Medium => FAMILY_MED,
            Weight::SemiBold => FAMILY_SEMI,
        };
        FontFamily::Name(name.into())
    }

    pub fn font(self, size: f32) -> FontId {
        FontId::new(size, self.family())
    }
}

pub fn body(size: f32) -> FontId {
    Weight::Regular.font(size)
}

/// Did [`install_fonts`] find a usable CJK face?
static CJK_FONT_FOUND: AtomicBool = AtomicBool::new(false);
static CJK_FONT_NAME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn cjk_font_found() -> bool {
    CJK_FONT_FOUND.load(Ordering::Relaxed)
}

pub fn cjk_font_name() -> Option<String> {
    CJK_FONT_NAME.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

const CJK_CANDIDATES: [&str; 8] = [
    "msyh.ttc",
    "msyhbd.ttc",
    "simhei.ttf",
    "simsun.ttc",
    "Deng.ttf",
    "msjh.ttc",
    "NotoSansCJKsc-Regular.otf",
    "NotoSansCJK-Regular.ttc",
];

fn cjk_font_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let windir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"));
    dirs.push(windir.join("Fonts"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(
            std::path::PathBuf::from(local)
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"),
        );
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        dirs.push(exe_dir.join("fonts"));
    }
    dirs
}

fn looks_like_font(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    if !matches!(
        &bytes[0..4],
        b"ttcf" | b"OTTO" | b"true" | [0x00, 0x01, 0x00, 0x00]
    ) {
        return false;
    }
    ab_glyph::FontRef::try_from_slice_and_index(bytes, 0).is_ok()
}

fn find_cjk_font_in_dirs(dirs: &[std::path::PathBuf]) -> Option<(Vec<u8>, String)> {
    for cand in CJK_CANDIDATES {
        for dir in dirs {
            let path = dir.join(cand);
            if let Ok(bytes) = std::fs::read(&path) {
                if looks_like_font(&bytes) {
                    return Some((bytes, cand.to_string()));
                }
            }
        }
    }
    None
}

fn find_cjk_font() -> Option<(Vec<u8>, String)> {
    find_cjk_font_in_dirs(&cjk_font_dirs())
}

pub fn install_fonts(ctx: &egui::Context) {
    let applied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut fonts = egui::FontDefinitions::empty();
        let mut cjk_name: Option<String> = None;

        let mut install = || -> Result<(), ()> {
            fonts.font_data.insert(
                FAMILY_LIGHT.to_owned(),
                egui::FontData::from_static(include_bytes!("fonts/GeistMono-Light.ttf")).into(),
            );
            fonts.font_data.insert(
                FAMILY_REG.to_owned(),
                egui::FontData::from_static(include_bytes!("fonts/GeistMono-Regular.ttf")).into(),
            );
            fonts.font_data.insert(
                FAMILY_MED.to_owned(),
                egui::FontData::from_static(include_bytes!("fonts/GeistMono-Medium.ttf")).into(),
            );
            fonts.font_data.insert(
                FAMILY_SEMI.to_owned(),
                egui::FontData::from_static(include_bytes!("fonts/GeistMono-SemiBold.ttf")).into(),
            );

            let cjk = find_cjk_font().and_then(|(bytes, name)| {
                std::panic::catch_unwind(|| egui::FontData::from_owned(bytes))
                    .ok()
                    .map(|data| (data, name))
            });
            CJK_FONT_FOUND.store(cjk.is_some(), Ordering::Relaxed);
            {
                let mut g = CJK_FONT_NAME.lock().unwrap_or_else(|e| e.into_inner());
                *g = cjk.as_ref().map(|(_, name)| name.clone());
            }
            cjk_name = cjk.map(|(data, _)| {
                let name = "cjk".to_owned();
                fonts.font_data.insert(name.clone(), data.into());
                name
            });

            for (fam, lead) in [
                (FontFamily::Name(FAMILY_LIGHT.into()), FAMILY_LIGHT),
                (FontFamily::Name(FAMILY_REG.into()), FAMILY_REG),
                (FontFamily::Name(FAMILY_MED.into()), FAMILY_MED),
                (FontFamily::Name(FAMILY_SEMI.into()), FAMILY_SEMI),
                (FontFamily::Proportional, FAMILY_REG),
                (FontFamily::Monospace, FAMILY_REG),
            ] {
                let mut list = vec![lead.to_owned()];
                if let Some(c) = &cjk_name {
                    list.push(c.clone());
                }
                for other in [FAMILY_REG, FAMILY_LIGHT, FAMILY_MED, FAMILY_SEMI] {
                    if other != lead && !list.iter().any(|n| n == other) {
                        list.push(other.to_owned());
                    }
                }
                fonts.families.insert(fam, list);
            }
            Ok(())
        };
        install()?;
        ctx.set_fonts(fonts.clone());
        Ok::<(), ()>(())
    }))
    .unwrap_or(Err(()));
    if applied.is_err() {
        CJK_FONT_FOUND.store(false, Ordering::Relaxed);
        *CJK_FONT_NAME.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut safe = egui::FontDefinitions::empty();
        safe.font_data.insert(
            FAMILY_REG.to_owned(),
            egui::FontData::from_static(include_bytes!("fonts/GeistMono-Regular.ttf")).into(),
        );
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            safe.families.insert(fam, vec![FAMILY_REG.to_owned()]);
        }
        ctx.set_fonts(safe);
    }
}

// ------------------------------------------------------------------ style ---

/// Apply CORE_DARK to egui's `Visuals`: zero radius, no shadows, 1 px
/// hairlines, and **no pure-white inverted widget blocks**. Active states are
/// `#1B2027` with a silver underline or 1 px silver outline.
pub fn install_style(ctx: &egui::Context) {
    let tk = t();
    let mut style = (*ctx.style()).clone();
    let v = &mut style.visuals;

    v.dark_mode = tk.dark;
    v.panel_fill = tk.bg;
    v.window_fill = tk.bg;
    v.faint_bg_color = tk.case;
    v.extreme_bg_color = tk.well;
    v.override_text_color = Some(tk.fg);
    v.window_stroke = Stroke::new(space::HAIR, tk.hair);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.window_rounding = Rounding::ZERO;
    v.menu_rounding = Rounding::ZERO;

    v.widgets.noninteractive.bg_fill = tk.case;
    v.widgets.noninteractive.weak_bg_fill = tk.case;
    v.widgets.noninteractive.bg_stroke = Stroke::new(space::HAIR, tk.hair);
    v.widgets.noninteractive.fg_stroke = Stroke::new(space::HAIR, tk.fg_soft);

    v.widgets.inactive.bg_fill = tk.case;
    v.widgets.inactive.weak_bg_fill = tk.case;
    v.widgets.inactive.bg_stroke = Stroke::new(space::HAIR, tk.hair);
    v.widgets.inactive.fg_stroke = Stroke::new(space::HAIR, tk.fg_soft);

    v.widgets.hovered.bg_fill = tk.panel_hi;
    v.widgets.hovered.weak_bg_fill = tk.panel_hi;
    v.widgets.hovered.bg_stroke = Stroke::new(space::HAIR, tk.line_dim);
    v.widgets.hovered.fg_stroke = Stroke::new(space::HAIR, tk.fg);

    // Active/selection fills derive from the palette so a light theme never
    // gets a dark #1B2027 block.
    let active_fill = tk.case_hi.gamma_multiply(if tk.dark { 1.35 } else { 0.90 });
    v.widgets.active.bg_fill = active_fill;
    v.widgets.active.weak_bg_fill = active_fill;
    v.widgets.active.bg_stroke = Stroke::new(space::HAIR, tk.silver);
    v.widgets.active.fg_stroke = Stroke::new(space::HAIR, tk.fg);

    v.widgets.open.bg_fill = tk.case_hi;
    v.widgets.open.weak_bg_fill = tk.case_hi;
    v.widgets.open.bg_stroke = Stroke::new(space::HAIR, tk.hair);
    v.widgets.open.fg_stroke = Stroke::new(space::HAIR, tk.fg);

    // Silver-grey selection, never white inversion.
    v.selection.bg_fill = active_fill;
    v.selection.stroke = Stroke::new(space::HAIR, tk.silver);

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = Rounding::ZERO;
        w.expansion = 0.0;
    }

    style.spacing.item_spacing = Vec2::new(space::UNIT, space::HALF);
    style.spacing.button_padding = Vec2::new(space::UNIT + 2.0, 3.0);
    style.spacing.menu_margin = egui::Margin::same(space::HAIR);
    style.spacing.slider_width = 110.0;
    style.spacing.interact_size.y = space::ROW;
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.floating = false;

    style.text_styles = [
        (egui::TextStyle::Heading, Weight::SemiBold.font(size::NUM)),
        (egui::TextStyle::Body, body(size::BODY)),
        (egui::TextStyle::Small, body(size::LABEL)),
        (egui::TextStyle::Button, Weight::Medium.font(size::LABEL)),
        (egui::TextStyle::Monospace, body(size::BODY)),
    ]
    .into_iter()
    .collect();

    ctx.set_style(style);
}

// ------------------------------------------------------- text primitives ---

fn upper(s: &str) -> std::borrow::Cow<'_, str> {
    if s.chars().any(char::is_lowercase) {
        std::borrow::Cow::Owned(s.to_uppercase())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        matches!(u,
            0x1100..=0x11FF
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
        )
    })
}

pub fn tracked(text: &str, size: f32, weight: Weight, color: Color32, tracking: f32) -> LayoutJob {
    let tracking = if has_cjk(text) { tracking * 0.45 } else { tracking };
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: weight.font(size),
            color,
            extra_letter_spacing: tracking,
            ..Default::default()
        },
    );
    job
}

pub fn micro(text: &str, color: Color32) -> LayoutJob {
    tracked(&upper(text), size::MICRO, Weight::Medium, color, track::MICRO)
}

#[allow(dead_code)]
pub fn tracked_fitted(
    ui: &egui::Ui,
    text: &str,
    size: f32,
    weight: Weight,
    color: Color32,
    tracking: f32,
    max_w: f32,
) -> LayoutJob {
    let width_of = |job: &LayoutJob| ui.fonts(|f| f.layout_job(job.clone()).size().x);
    let full = tracked(text, size, weight, color, tracking);
    if width_of(&full) <= max_w || text.is_empty() {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let probe: String = chars[..mid].iter().collect::<String>() + "…";
        if width_of(&tracked(&probe, size, weight, color, tracking)) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let cut: String = chars[..lo].iter().collect::<String>() + "…";
    tracked(&cut, size, weight, color, tracking)
}

pub fn label(text: &str, color: Color32) -> LayoutJob {
    tracked(text, size::LABEL, Weight::Regular, color, track::LABEL)
}

pub fn num(text: &str, size: f32, weight: Weight, color: Color32) -> LayoutJob {
    tracked(text, size, weight, color, 0.0)
}

// ---------------------------------------------------- painter primitives ---

#[inline]
fn snap(v: f32, ppp: f32) -> f32 {
    (v * ppp).round() / ppp
}

pub fn hline(p: &egui::Painter, x: Rangef, y: f32, color: Color32) {
    let ppp = p.ctx().pixels_per_point();
    p.hline(x, snap(y, ppp), Stroke::new(space::HAIR, color));
}

pub fn vline(p: &egui::Painter, x: f32, y: Rangef, color: Color32) {
    let ppp = p.ctx().pixels_per_point();
    p.vline(snap(x, ppp), y, Stroke::new(space::HAIR, color));
}

pub fn box_line(p: &egui::Painter, rect: Rect, color: Color32) {
    p.rect_stroke(rect, Rounding::ZERO, Stroke::new(space::HAIR, color));
}

pub fn corner_marks(p: &egui::Painter, rect: Rect, len: f32, color: Color32) {
    let s = Stroke::new(space::HAIR, color);
    let v = 2.0;
    let (l, t, r, b) = (
        rect.left() - v,
        rect.top() - v,
        rect.right() + v,
        rect.bottom() + v,
    );
    p.line_segment([Pos2::new(l, t), Pos2::new(l + len, t)], s);
    p.line_segment([Pos2::new(l, t), Pos2::new(l, t + len)], s);
    p.line_segment([Pos2::new(r, t), Pos2::new(r - len, t)], s);
    p.line_segment([Pos2::new(r, t), Pos2::new(r, t + len)], s);
    p.line_segment([Pos2::new(l, b), Pos2::new(l + len, b)], s);
    p.line_segment([Pos2::new(l, b), Pos2::new(l, b - len)], s);
    p.line_segment([Pos2::new(r, b), Pos2::new(r - len, b)], s);
    p.line_segment([Pos2::new(r, b), Pos2::new(r, b + len)], s);
}

fn arc_line(p: &egui::Painter, center: Pos2, radius: f32, a0: f32, a1: f32, stroke: Stroke) {
    let steps = ((a1 - a0).abs() / 0.22).ceil().max(2.0) as usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|k| {
            let a = a0 + (a1 - a0) * k as f32 / steps as f32;
            Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    p.add(egui::Shape::line(pts, stroke));
}

/// Rewritten thermal core instrument (see `crate::ui::thermal_core` for the
/// interactive 270° reactor). Kept as a small standalone painter helper for
/// the radial gauge frame and the four flow rings.
#[allow(dead_code)]
pub fn reactor(p: &egui::Painter, center: Pos2, r: f32, heat: f32, phase: f32) {
    let tk = t();
    let heat = heat.clamp(0.0, 1.0);
    let start = -std::f32::consts::FRAC_PI_2;
    arc_line(p, center, r * 0.80, start, start + 0.75 * std::f32::consts::TAU * heat,
             Stroke::new(2.5_f32, tk.thermal_ramp(heat)));
    for k in 0..3 {
        let a0 = phase + k as f32 * std::f32::consts::TAU / 3.0;
        arc_line(p, center, r * 0.40, a0, a0 + 0.55, Stroke::new(1.5_f32, tk.accent));
    }
    p.circle_filled(center, 1.6, tk.silver);
}

// -------------------------------------------------------- widget helpers ---

/// A segmented control chip. Selected = `#1B2027` fill + 1 px `#DCE4F0`
/// underline at the bottom (never a solid white block).
///
/// The response comes from a single `allocate_exact_size` so egui assigns a
/// unique auto id per call — same-label chips must stay distinct click targets.
pub fn chip(ui: &mut egui::Ui, text: &str, on: bool) -> egui::Response {
    let tk = t();
    let text_up = upper(text);
    let galley = ui.fonts(|f| {
        f.layout_job(tracked(
            &text_up,
            size::MICRO,
            if on { Weight::SemiBold } else { Weight::Medium },
            if on { tk.silver } else { tk.fg_soft },
            track::MICRO,
        ))
    });
    let pad = Vec2::new(space::UNIT, 2.0);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(rect, Rounding::ZERO, hex(0x1B2027));
        box_line(p, rect, tk.line_dim);
        hline(p, Rangef::new(rect.left(), rect.right()), rect.bottom() - 0.5, tk.silver);
        p.galley(
            Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0),
            galley,
            tk.silver,
        );
    } else {
        let border = if resp.hovered() { tk.line_dim } else { tk.hair };
        box_line(p, rect, border);
        p.galley(
            Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0),
            galley,
            if resp.hovered() { tk.fg } else { tk.fg_soft },
        );
    }
    resp
}

/// Uppercase/underline chip for tabs in the top bar: active = 1 px silver
/// bottom line + `#1B2027` fill, no box around inactive tabs.
pub fn tab_chip(ui: &mut egui::Ui, text: &str, on: bool, height: f32) -> egui::Response {
    let tk = t();
    let galley = ui.fonts(|f| {
        f.layout_job(tracked(
            text,
            size::MICRO,
            if on { Weight::SemiBold } else { Weight::Medium },
            if on { tk.silver } else { tk.muted },
            track::MICRO,
        ))
    });
    let w = galley.size().x + space::COL;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), egui::Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(rect, Rounding::ZERO, hex(0x1B2027));
        hline(p, Rangef::new(rect.left(), rect.right()), rect.bottom() - 0.5, tk.silver);
    } else if resp.hovered() {
        hline(p, Rangef::new(rect.left(), rect.right()), rect.bottom() - 0.5, tk.line_dim);
    }
    p.galley(
        Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0),
        galley,
        if on { tk.silver } else if resp.hovered() { tk.fg } else { tk.muted },
    );
    resp
}

/// Chip whose label is not uppercased (for ids, numbers, CJK).
pub fn chip_raw(ui: &mut egui::Ui, text: &str, on: bool, color: Color32) -> egui::Response {
    let tk = t();
    let galley = ui.fonts(|f| {
        f.layout_job(tracked(text, size::MICRO, Weight::Medium, color, track::MICRO))
    });
    let pad = Vec2::new(space::UNIT, 2.0);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(rect, Rounding::ZERO, hex(0x1B2027));
        box_line(p, rect, tk.accent);
    } else {
        box_line(p, rect, if resp.hovered() { tk.line_dim } else { tk.hair });
    }
    let col = if on { tk.silver } else { color };
    p.galley(
        Pos2::new(rect.center().x - galley.size().x / 2.0, rect.center().y - galley.size().y / 2.0),
        galley,
        col,
    );
    resp
}

/// A plain-text status marker: no box, no hover affordance.
pub fn status_badge(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    let galley = ui.fonts(|f| {
        f.layout_job(tracked(text, size::MICRO, Weight::Medium, color, track::MICRO))
    });
    let pad = Vec2::new(space::UNIT, 2.0);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + pad * 2.0, egui::Sense::hover());
    ui.painter().galley(
        Pos2::new(rect.left() + pad.x, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    resp
}

/// Secondary action button: `#DCE4F0` ink-on-silver only when `primary`,
/// otherwise a quiet hairline button. Size is fixed to 28 px height.
pub fn action_button(
    ui: &mut egui::Ui,
    text: &str,
    primary: bool,
    height: f32,
) -> egui::Response {
    let tk = t();
    let galley = ui.fonts(|f| {
        f.layout_job(tracked(text, size::BODY, Weight::Medium, tk.bg, 0.0))
    });
    let w = (galley.size().x + space::COL).max(72.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), egui::Sense::click());
    let p = ui.painter();
    if primary {
        let fill = if resp.hovered() { tk.fg } else { tk.silver };
        p.rect_filled(rect, Rounding::ZERO, fill);
    } else {
        p.rect_filled(
            rect,
            Rounding::ZERO,
            if resp.hovered() { tk.panel_hi } else { tk.case },
        );
        box_line(p, rect, if resp.hovered() { tk.line_dim } else { tk.hair });
    }
    let tgalley = if primary {
        galley
    } else {
        ui.fonts(|f| {
            f.layout_job(tracked(
                text,
                size::BODY,
                Weight::Medium,
                if resp.hovered() { tk.fg } else { tk.fg_soft },
                0.0,
            ))
        })
    };
    p.galley(
        Pos2::new(rect.center().x - tgalley.size().x / 2.0, rect.center().y - tgalley.size().y / 2.0),
        tgalley,
        if primary { tk.on_accent } else if resp.hovered() { tk.fg } else { tk.fg_soft },
    );
    resp
}

pub fn number_field(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
    decimals: usize,
    width: f32,
) -> (Rect, egui::Response) {
    let tk = t();
    let resp = ui.add_sized(
        [width, space::ROW],
        egui::DragValue::new(value)
            .range(range)
            .speed(0.5)
            .fixed_decimals(decimals)
            .suffix(suffix),
    );
    if resp.hovered() {
        ui.painter().rect_stroke(
            resp.rect.expand(1.0),
            Rounding::ZERO,
            egui::Stroke::new(space::HAIR, tk.line_dim),
        );
    }
    (resp.rect, resp)
}

pub fn section(ui: &mut egui::Ui, title: &str, count: Option<&str>) -> Rect {
    let tk = t();
    let text = match count {
        Some(c) => format!("{} — {}", upper(title), c),
        None => upper(title).into_owned(),
    };
    let job = tracked(&text, size::MICRO, Weight::SemiBold, tk.muted, track::MICRO);
    let galley = ui.fonts(|f| f.layout_job(job));
    let h = (galley.size().y + space::UNIT).max(space::ROW * 0.8);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), egui::Sense::hover());
    let p = ui.painter();
    let ty = rect.center().y;
    p.galley(Pos2::new(rect.left(), ty - galley.size().y / 2.0), galley.clone(), tk.muted);
    let x0 = rect.left() + galley.size().x + space::UNIT;
    if x0 < rect.right() - space::UNIT {
        hline(p, Rangef::new(x0, rect.right()), ty, tk.hair);
    }
    rect
}

/// Inset panel body: `case` fill, 1 px hairline, 12/8 padding.
pub fn panel_frame() -> egui::Frame {
    let tk = t();
    egui::Frame::none()
        .fill(tk.case)
        .stroke(Stroke::new(space::HAIR, tk.hair))
        .inner_margin(egui::Margin::symmetric(space::COL, space::UNIT + 2.0))
}

/// A compact readout: micro label above, NUM below (never ≥20pt outside Hero).
pub fn readout(
    ui: &mut egui::Ui,
    label_text: &str,
    value: &str,
    unit: &str,
    value_color: Color32,
    width: f32,
) -> Rect {
    let tk = t();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 46.0), egui::Sense::hover());
    let p = ui.painter();
    let job = micro(label_text, tk.muted);
    let galley = ui.fonts(|f| f.layout_job(job));
    p.galley(Pos2::new(rect.left(), rect.top() + 3.0), galley.clone(), tk.muted);

    let vjob = tracked(value, size::NUM, Weight::Medium, value_color, 0.0);
    let vgalley = ui.fonts(|f| f.layout_job(vjob));
    let unit_w = if unit.is_empty() {
        0.0
    } else {
        let ujob = tracked(unit, size::LABEL, Weight::Regular, tk.muted, track::LABEL);
        let ug = ui.fonts(|f| f.layout_job(ujob));
        let w = ug.size().x;
        p.galley(
            Pos2::new(rect.left() + vgalley.size().x + 4.0, rect.top() + 42.0 - ug.size().y),
            ug,
            tk.muted,
        );
        w + 4.0
    };
    p.galley(
        Pos2::new(rect.left(), rect.top() + 42.0 - vgalley.size().y),
        vgalley,
        value_color,
    );
    let _ = unit_w;
    hline(p, Rangef::new(rect.left(), rect.right()), rect.bottom() - 1.0, tk.hair);
    rect
}

#[allow(dead_code)]
pub fn bar_at(p: &egui::Painter, rect: Rect, pct: f32, fill: Color32) {
    let tk = t();
    p.rect_filled(rect, Rounding::ZERO, tk.well);
    box_line(p, rect, tk.hair);
    let f = (pct / 100.0).clamp(0.0, 1.0);
    let w = (rect.width() - 2.0) * f;
    if w > 0.5 {
        p.rect_filled(
            Rect::from_min_size(
                Pos2::new(rect.left() + 1.0, rect.top() + 1.0),
                Vec2::new(w, rect.height() - 2.0),
            ),
            Rounding::ZERO,
            fill,
        );
    }
}

pub fn spark(
    p: &egui::Painter,
    rect: Rect,
    values: &[f32],
    vmin: f32,
    vmax: f32,
    color: Color32,
) {
    if values.len() < 2 || vmax <= vmin {
        return;
    }
    let pts: Vec<Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + rect.width() * i as f32 / (values.len() - 1) as f32;
            let f = ((v - vmin) / (vmax - vmin)).clamp(0.0, 1.0);
            Pos2::new(x, rect.bottom() - f * rect.height())
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(space::HAIR, color)));
}

#[allow(dead_code)]
pub fn gauge(ui: &mut egui::Ui, value_pct: f32, target_pct: Option<f32>, fill: Color32, height: f32) -> Rect {
    let tk = t();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, Rounding::ZERO, tk.well);
    box_line(p, rect, tk.hair);
    let f = (value_pct / 100.0).clamp(0.0, 1.0);
    let w = (rect.width() - 2.0) * f;
    if w > 0.0 {
        let fill_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 1.0, rect.top() + 1.0),
            Vec2::new(w, rect.height() - 2.0),
        );
        p.rect_filled(fill_rect, Rounding::ZERO, fill);
    }
    if let Some(tg) = target_pct {
        if (0.0..=100.0).contains(&tg) {
            let x = rect.left() + 1.0 + (rect.width() - 2.0) * tg / 100.0;
            vline(p, x, Rangef::new(rect.top(), rect.bottom()), tk.silver);
        }
    }
    rect
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Headless {
        ctx: egui::Context,
        time: f64,
        screen: egui::Rect,
    }

    impl Headless {
        fn new() -> Self {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            Self {
                ctx,
                time: 0.0,
                screen: egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0)),
            }
        }

        fn frame(
            &mut self,
            events: Vec<egui::Event>,
            body: impl FnOnce(&mut egui::Ui),
        ) -> egui::FullOutput {
            let raw = egui::RawInput {
                screen_rect: Some(self.screen),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.time += 1.0 / 30.0;
            let mut body = Some(Box::new(body) as Box<dyn FnOnce(&mut egui::Ui)>);
            self.ctx.run(raw, move |ctx| {
                if let Some(body) = body.take() {
                    egui::CentralPanel::default().show(ctx, |ui| body(ui));
                }
            })
        }
    }

    fn click(pos: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        }
    }

    fn clicked_none(flags: &[bool]) -> bool {
        flags.iter().all(|c| !*c)
    }

    #[test]
    fn same_label_chips_are_distinct_targets_and_click_independently() {
        let mut h = Headless::new();
        let (rects, ids) = {
            let mut rects = Vec::new();
            let mut ids = Vec::new();
            let mut clicks = Vec::new();
            h.frame(vec![], |ui| {
                for _ in 0..7 {
                    let r = chip(ui, "曲线", false);
                    ids.push(r.id);
                    rects.push(r.rect);
                    clicks.push(r.clicked());
                }
            });
            assert!(clicks.iter().all(|c| !*c), "no clicks without input");
            (rects, ids)
        };
        assert_eq!(rects.len(), 7);
        for (i, a) in ids.iter().enumerate() {
            for b in ids.iter().skip(i + 1) {
                assert_ne!(a, b, "chip {i} shares its id with another chip");
            }
        }
        for r in &rects {
            assert!(r.width() > 10.0 && r.height() > 8.0, "degenerate chip rect {r:?}");
        }

        let target = rects[3].center();
        let pressed = {
            let mut clicks = Vec::new();
            h.frame(vec![click(target, true)], |ui| {
                for _ in 0..7 {
                    clicks.push(chip(ui, "曲线", false).clicked());
                }
            });
            clicks
        };
        assert!(clicked_none(&pressed), "a press alone must not count as a click");

        let clicked = {
            let mut clicks = Vec::new();
            h.frame(vec![click(target, false)], |ui| {
                for _ in 0..7 {
                    clicks.push(chip(ui, "曲线", false).clicked());
                }
            });
            clicks
        };
        for (i, c) in clicked.iter().enumerate() {
            assert_eq!(
                *c,
                i == 3,
                "chip {i} {}respond to the click on chip #3",
                if *c { "must not " } else { "must " }
            );
        }
    }

    #[test]
    fn raw_chips_and_hovered_border_track_the_pointer() {
        let mut h = Headless::new();
        let (rects, _ids) = {
            let mut rects = Vec::new();
            let mut ids = Vec::new();
            h.frame(vec![], |ui| {
                for _ in 0..2 {
                    let r = chip_raw(ui, "nct:PECI_0 (CPU)", false, t().fg_soft);
                    ids.push(r.id);
                    rects.push(r.rect);
                }
            });
            assert_ne!(ids[0], ids[1], "same-label chip_raw ids collide");
            (rects, ids)
        };
        let hovered = {
            let mut flags = Vec::new();
            h.frame(vec![egui::Event::PointerMoved(rects[0].center())], |ui| {
                for _ in 0..2 {
                    flags.push(chip_raw(ui, "nct:PECI_0 (CPU)", false, t().fg_soft).hovered());
                }
            });
            flags
        };
        assert!(hovered[0], "chip #0 should be hovered");
        assert!(!hovered[1], "chip #1 should not be hovered");
    }

    #[test]
    fn core_dark_invariant_holds() {
        let tk = t();
        assert_eq!(tk, CORE_DARK);
        assert_eq!(tk.bg, hex(0x08090B));
        assert_eq!(tk.panel, hex(0x0D0F12));
        assert_eq!(tk.case, hex(0x12161B));
        assert_eq!(tk.case_hi, hex(0x171B21));
        assert_eq!(tk.silver, hex(0xDCE4F0));
        assert_eq!(tk.warn, hex(0xFF7A01));
        assert_eq!(tk.hot, hex(0xFF4D3D));
    }

    #[test]
    fn cjk_labels_get_damped_tracking() {
        let t_of = |j: LayoutJob| j.sections[0].format.extra_letter_spacing;
        let latin = tracked("DUTY 45", 10.0, Weight::Medium, Color32::WHITE, 1.7);
        let mixed = tracked("温度 - 04", 10.0, Weight::Medium, Color32::WHITE, 1.7);
        assert!((t_of(latin) - 1.7).abs() < 1e-4);
        let c = t_of(mixed);
        assert!((c - 1.7 * 0.45).abs() < 1e-4, "CJK tracking should be damped to 45%, got {c}");
    }

    #[test]
    fn temp_ramp_uses_78_and_88_thresholds() {
        let tk = CORE_DARK;
        assert_eq!(tk.temp_color(30.0), tk.fg_soft);
        assert_eq!(tk.temp_color(50.0), tk.fg);
        assert_eq!(tk.temp_color(77.9), tk.fg);
        assert_eq!(tk.temp_color(78.0), tk.warn);
        assert_eq!(tk.temp_color(88.0), tk.hot);
        assert_eq!(tk.thermal_ramp(0.0), tk.line_dim);
        assert_eq!(tk.thermal_ramp(1.0), tk.hot);
    }

    #[test]
    fn corrupt_font_candidates_are_skipped() {
        assert!(looks_like_font(include_bytes!("fonts/GeistMono-Regular.ttf")));
        assert!(!looks_like_font(b"not a font"));
        assert!(!looks_like_font(b"ttcf"));
        assert!(!looks_like_font(b"\x00\x01\x00\x00garbage"));
        let base = std::env::temp_dir().join(format!(
            "fan-tune-font-corrupt-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("msyh.ttc"), b"\x00\x01\x00\x00garbage").unwrap();
        let good = include_bytes!("fonts/GeistMono-Regular.ttf");
        std::fs::write(base.join("simhei.ttf"), good).unwrap();
        let found = find_cjk_font_in_dirs(&[base.clone()]).expect("fallback must be found");
        assert_eq!(found.1, "simhei.ttf");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cjk_font_search_follows_candidate_priority_and_dirs() {
        let base = std::env::temp_dir().join(format!(
            "fan-tune-font-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let good = include_bytes!("fonts/GeistMono-Regular.ttf");
        std::fs::write(dir_a.join("simhei.ttf"), good).unwrap();
        std::fs::write(dir_b.join("msyh.ttc"), good).unwrap();
        let dirs = vec![dir_a.clone(), dir_b.clone()];
        let found = find_cjk_font_in_dirs(&dirs).expect("a face must be found");
        assert_eq!(found.1, "msyh.ttc", "msyh outranks simhei regardless of dir order");
        assert_eq!(found.0, good);

        std::fs::remove_file(dir_b.join("msyh.ttc")).unwrap();
        assert_eq!(find_cjk_font_in_dirs(&dirs).unwrap().1, "simhei.ttf");

        std::fs::remove_file(dir_a.join("simhei.ttf")).unwrap();
        std::fs::write(dir_a.join("Deng.ttf"), good).unwrap();
        assert_eq!(find_cjk_font_in_dirs(&dirs).unwrap().1, "Deng.ttf");

        let empty = vec![base.join("missing")];
        assert!(find_cjk_font_in_dirs(&empty).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn power_traces_keep_distinct_semantic_colors() {
        let tk = CORE_DARK;
        assert_eq!(tk.power_color(), tk.fg);
        assert_eq!(tk.gpu_power_color(), tk.line_dim);
        assert_ne!(tk.power_color(), tk.accent);
        assert_ne!(tk.power_color(), tk.fg_soft);
        assert_ne!(tk.gpu_power_color(), tk.accent);
        assert_ne!(tk.gpu_power_color(), tk.fg_soft);
        assert_ne!(tk.gpu_power_color(), tk.power_color());
    }
}
