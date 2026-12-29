//! THERMAL CORE — the interactive heat/flow instrument.
//!
//! Two rendering paths for exactly the same geometry:
//! * **Wgpu** (default backend): a `Shape::Callback` carrying a WGSL analytic
//!   radial/polar shader drawn into egui's own render pass with additive blend.
//!   `CallbackResources` caches the pipeline once for the process lifetime.
//! * **Glow** (fallback): a CPU `Mesh` with per-vertex interpolated colours plus
//!   additive `Color32` layers — slightly flatter, fully functional.
//!
//! The flow field is driven by real high-frequency quantities: measured RPM and
//! `core_impulse` (injected on duty command / RPM changes, exponentially decayed
//! with `stable_dt`). When RPM is unavailable the flow freezes and dims; it
//! never spins on the 2-second `duty_hist` plateau.

use eframe::egui;
use egui::{Color32, Mesh, Pos2, Rect, Shape, Stroke};

use super::theme;

/// 270° arc start angle: -90° (top), clockwise in egui's screen coordinate space.
pub const ARC_START: f32 = -std::f32::consts::FRAC_PI_2;
pub const ARC_SWEEP: f32 = 1.5 * std::f32::consts::PI;

/// Pure geometry helper: point on an arc for a 0..1 fraction of the 270° sweep.
pub fn arc_pos(center: Pos2, radius: f32, frac: f32) -> Pos2 {
    let a = ARC_START + ARC_SWEEP * frac.clamp(0.0, 1.0);
    Pos2::new(center.x + radius * a.cos(), center.y + radius * a.sin())
}

/// Convert a pointer position to a 0..1 duty/fraction on the 270° arc.
/// The 90° dead zone at the bottom-left/bottom-right maps to the nearest end.
pub fn pointer_to_frac(center: Pos2, pos: Pos2) -> f32 {
    // egui angles are clockwise from +X (screen Y grows down).
    let mut a = (pos.y - center.y).atan2(pos.x - center.x) - ARC_START;
    while a < 0.0 {
        a += std::f32::consts::TAU;
    }
    while a >= std::f32::consts::TAU {
        a -= std::f32::consts::TAU;
    }
    if a <= ARC_SWEEP {
        (a / ARC_SWEEP).clamp(0.0, 1.0)
    } else if a - ARC_SWEEP < std::f32::consts::TAU - a {
        1.0
    } else {
        0.0
    }
}

/// Uniforms for the analytic GPU thermal core shader. All values are plain
/// floats and pass straight through `queue.write_buffer` with `bytemuck`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct CoreUniforms {
    pub duty: f32,
    /// thermal load 0..1, from the selected channel's temperature source
    pub heat: f32,
    /// measured RPM of the selected channel (0 = no reading → flow freezes)
    pub rpm: f32,
    /// on the GPU path: physical impulse 0..1; on the CPU painter path:
    /// actual measured duty 0..100 for the command-vs-measured lag sector
    pub impulse: f32,
    pub time: f32,
    pub warn_level: f32,
    pub reduced_motion: f32,
    pub active: f32,
}

impl CoreUniforms {
    /// Explicit little-endian byte encoding — avoids a direct `bytemuck`
    /// dependency in Cargo.toml while matching WGSL's uniform layout exactly.
    #[allow(dead_code)]
    pub fn as_bytes(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, v) in [
            self.duty, self.heat, self.rpm, self.impulse,
            self.time, self.warn_level, self.reduced_motion, self.active,
        ]
        .iter()
        .enumerate()
        {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }
}

/// WGSL: analytic radial glow + polar flow field, no vertex colour banding.
/// Additive blend into egui's existing render pass (no offscreen FBO bloom).

const CORE_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

struct Uniforms {
    duty: f32,
    heat: f32,
    rpm: f32,
    impulse: f32,
    time: f32,
    warn_level: f32,
    reduced_motion: f32,
    active: f32,
};

@group(0) @binding(0) var<uniform> u: Uniforms;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var p = array<vec2f, 6>(
        vec2f(-1.0, -1.0), vec2f(1.0, -1.0), vec2f(-1.0, 1.0),
        vec2f(-1.0, 1.0), vec2f(1.0, -1.0), vec2f(1.0, 1.0),
    );
    var out: VsOut;
    out.pos = vec4f(p[vi], 0.0, 1.0);
    out.uv = p[vi] * 0.5 + vec2f(0.5, -0.5);
    return out;
}

fn thermal(heat: f32) -> vec3f {
    let slate = vec3f(0.290, 0.333, 0.388);
    let silver = vec3f(0.863, 0.894, 0.941);
    let warn = vec3f(1.000, 0.478, 0.004);
    let hot = vec3f(1.000, 0.302, 0.239);
    if (heat < 0.45) {
        return mix(slate, silver, heat / 0.45);
    }
    if (heat < 0.78) {
        return mix(silver, warn, (heat - 0.45) / 0.33);
    }
    return mix(warn, hot, (heat - 0.78) / 0.22);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4f {
    let p = in.uv - vec2f(0.5, 0.5);
    let r = length(p) * 2.0;
    if (r > 1.0) {
        return vec4f(0.0);
    }
    let angle = atan2(p.y, p.x);
    // 270° arc from -PI/2; normalize to 0..1 clockwise
    var a = (angle + 1.57079633) / 4.71238898;
    a = fract(a + 1.0);

    let flow = mix(0.25, 1.0, clamp(u.rpm / 3000.0, 0.0, 1.0));
    let speed = (0.08 + (u.rpm / 3000.0) * 0.35 + u.impulse * 2.4) * (1.0 - u.reduced_motion);
    let t = u.time * speed;

    // Analytic radial core: bright centre falloff, cool silver-blue halo
    let core = exp(-r * r * 11.0_f32) * (0.055 + 0.075 * u.duty + 0.11 * u.impulse);
    let halo = exp(-pow((r - 0.58_f32) * 4.2_f32, 2.0_f32)) * (0.020 + 0.028 * u.duty);
    let base_col = vec3f(0.561, 0.659, 0.769); // #8FA8C4
    let bright_col = vec3f(0.863, 0.894, 0.941); // #DCE4F0

    // Polar stream lines: 24 filaments, three radial rings, phase driven by
    // real RPM + impulse. Smooth analytic envelope, no 8-bit quantized bands.
    let ring = exp(-pow((r - 0.50_f32) * 16.0_f32, 2.0_f32)) * 0.55
             + exp(-pow((r - 0.66_f32) * 14.0_f32, 2.0_f32)) * 0.75
             + exp(-pow((r - 0.82_f32) * 12.0_f32, 2.0_f32)) * 0.45;
    let phase = angle * 24.0 / 6.2831853 - t * 6.0;
    let strand = pow(0.5 + 0.5 * cos(phase * 6.2831853), 14.0);
    let streak = (0.35 + 0.65 * u.impulse) * (0.55 + 0.45 * flow);
    let stream = ring * strand * streak * 0.16;

    // Thermal load arc on the outer radius, colored by the thermal ramp
    let arc_mask = step(a, clamp(u.heat, 0.0, 1.0)) * exp(-pow((r - 0.86_f32) * 48.0_f32, 2.0_f32));
    let arc_glow = arc_mask * 0.11;

    // Alarm breathing, strictly <1% of the window area
    let breath = 0.5 + 0.5 * sin(u.time * 2.4);
    let alarm = u.warn_level * breath * exp(-r * r * 9.0_f32) * 0.09;

    let col = base_col * (core + halo + stream * u.active)
            + bright_col * (stream * 0.45 * u.active + core * 0.35)
            + thermal(u.heat) * (arc_glow * u.active + alarm * vec3f(1.0, 0.45, 0.12));

    return vec4f(col, 0.0); // alpha 0 + additive blend = pure additive light
}
"#;


struct CoreGpu {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}


pub struct ThermalCorePass {
    pub uniforms: CoreUniforms,
}


impl egui_wgpu::CallbackTrait for ThermalCorePass {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if callback_resources.get::<CoreGpu>().is_none() {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("thermal-core-wgsl"),
                source: wgpu::ShaderSource::Wgsl(CORE_WGSL.into()),
            });
            let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("thermal-core-bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("thermal-core-pipeline-layout"),
                bind_group_layouts: &[&bind_group_layout],
                push_constant_ranges: &[],
            });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("thermal-core-pipeline"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: "vs_main",
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: match std::env::var("FAN_TUNE_WGPU_FORMAT").as_deref() {
                            Ok("rgba8unorm") => wgpu::TextureFormat::Rgba8Unorm,
                            _ => wgpu::TextureFormat::Bgra8Unorm,
                        },
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent::REPLACE,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            });
            let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("thermal-core-uniforms"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("thermal-core-bg"),
                layout: &bind_group_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buffer.as_entire_binding(),
                }],
            });
            callback_resources.insert(CoreGpu {
                pipeline,
                bind_group_layout,
                uniform_buffer,
                bind_group,
            });
        }
        let gpu = callback_resources.get::<CoreGpu>().unwrap();
        queue.write_buffer(&gpu.uniform_buffer, 0, &self.uniforms.as_bytes());
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(gpu) = callback_resources.get::<CoreGpu>() else {
            return;
        };
        let _ = &gpu.bind_group_layout;
        render_pass.set_pipeline(&gpu.pipeline);
        render_pass.set_bind_group(0, &gpu.bind_group, &[]);
        render_pass.draw(0..6, 0..1);
    }
}

/// CPU fallback for the Glow backend: the same radial + polar field, expressed
/// as a `Mesh` fan with interpolated vertex colours plus additive highlights.
fn cpu_core_glow(p: &egui::Painter, rect: Rect, u: &CoreUniforms) {
    let center = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;
    let tk = theme::t();
    let mut mesh = Mesh::with_texture(egui::TextureId::default());
    let rings = 12;
    let segs = 48;
    let intensity = (0.10 + 0.06 * u.duty + 0.08 * u.impulse) * u.active;
    // Blend the theme's core_glow token outward so the cabin shows ~20 grey
    // levels of radial depth rather than a flat fill.
    let c0 = Color32::from_rgb(
        (tk.core_glow.r() as f32 * (1.0 + intensity * 2.2)).min(255.0) as u8,
        (tk.core_glow.g() as f32 * (1.0 + intensity * 2.2)).min(255.0) as u8,
        (tk.core_glow.b() as f32 * (1.0 + intensity * 2.2)).min(255.0) as u8,
    );
    let c1 = tk.core_edge;
    let mut idx = Vec::with_capacity((rings + 1) * (segs + 1));
    for ri in 0..=rings {
        let rf = ri as f32 / rings as f32;
        let fall = (-rf * rf * 6.0_f32).exp();
        let col = Color32::lerp_to_gamma(&c1, c0, fall);
        for si in 0..=segs {
            let a = si as f32 * std::f32::consts::TAU / segs as f32;
            let pos = Pos2::new(center.x + r * rf * a.cos(), center.y + r * rf * a.sin());
            idx.push(mesh.vertices.len() as u32);
            mesh.colored_vertex(pos, col);
        }
    }
    let stride = segs + 1;
    for ri in 0..rings {
        for si in 0..segs {
            let a = idx[ri * stride + si];
            let b = idx[ri * stride + si + 1];
            let c = idx[(ri + 1) * stride + si];
            let d = idx[(ri + 1) * stride + si + 1];
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }
    p.add(Shape::mesh(mesh));
}

/// Full interactive core painting: radial glow (GPU/CPU), 24 flow streamlines,
/// 270° thermal load arc, second actual-duty ring, command-vs-measured lag
/// sector, ticks, Hero number, status line and 8 px white drag handle.
///
/// Returns the painter `Rect` so the caller can register interaction on the
/// exact same area.
#[allow(clippy::too_many_arguments)]
pub fn paint_core(
    p: &egui::Painter,
    rect: Rect,
    wgpu_active: bool,
    u: &CoreUniforms,
    hero_text: &str,
    hero_size: f32,
    sub_text: &str,
    channels_pct: &[Option<f32>],
    pulse_active: bool,
    curve_hint: bool,
    read_only: bool,
) {
    let tk = theme::t();
    let center = rect.center();
    let r = (rect.width().min(rect.height() - 64.0) * 0.34_f32).clamp(96.0, 172.0);
    let time = if u.reduced_motion > 0.5 { 0.0 } else { u.time };
    let flow_frozen = u.rpm <= 0.0;

    // 1. Radial core + polar field: WGSL shader only when explicitly opted in
    //    (an unverified surface format caused a silent blank core on Wgpu),
    //    otherwise the CPU Mesh + polyline path below draws the entire field.
    let wgsl_opt_in = wgpu_active && std::env::var_os("FAN_TUNE_WGPU_FORMAT").is_some();
    if wgsl_opt_in {
        p.add(Shape::Callback(egui::PaintCallback {
            rect,
            callback: std::sync::Arc::new(egui_wgpu::Callback::new_paint_callback(
                rect,
                ThermalCorePass { uniforms: *u },
            )),
        }));
    } else {
        cpu_core_glow(p, rect, u);
    }

    if wgsl_opt_in {
        // The WGSL pass draws the polar field, thermal arc and rings itself.
        // CPU overlays are skipped to avoid double-brightening the field.
        return;
    }

    // 2. Structure: faint concentric rings and 12 ticks.
    p.circle_stroke(center, r, Stroke::new(1.0_f32, tk.hair));
    p.circle_stroke(center, r * 0.72, Stroke::new(1.0_f32, tk.line_faint.gamma_multiply(0.65)));
    p.circle_stroke(center, r * 0.44, Stroke::new(1.0_f32, tk.line_faint.gamma_multiply(0.45)));
    for k in 0..=12 {
        let a = ARC_START + ARC_SWEEP * k as f32 / 12.0;
        let inner = if k % 3 == 0 { r + 2.0 } else { r + 5.0 };
        p.line_segment(
            [
                Pos2::new(center.x + inner * a.cos(), center.y + inner * a.sin()),
                Pos2::new(center.x + (r + 9.0) * a.cos(), center.y + (r + 9.0) * a.sin()),
            ],
            Stroke::new(1.0_f32, if k % 3 == 0 { tk.line_dim } else { tk.line_faint }),
        );
    }

    // 3. 24 streamlines across 3 rings. Velocity comes from real RPM +
    //    core_impulse; when there is no RPM reading the flow freezes and dims.
    let omega = 0.08 + (u.rpm / 3000.0) * 0.35 + u.impulse * 2.4;
    let phase = if u.reduced_motion > 0.5 { 0.0 } else { time * omega };
    let alpha = if flow_frozen { 24 } else { (90.0 + u.impulse * 70.0).clamp(90.0, 160.0) as u8 };
    let flow_col = if u.warn_level > 0.5 {
        Color32::from_rgba_unmultiplied(tk.warn.r(), tk.warn.g(), tk.warn.b(), alpha)
    } else {
        Color32::from_rgba_unmultiplied(tk.accent.r(), tk.accent.g(), tk.accent.b(), alpha)
    };
    let bright_col = Color32::from_rgba_unmultiplied(
        tk.silver.r(), tk.silver.g(), tk.silver.b(),
        if flow_frozen { 20 } else { (70.0 + u.impulse * 90.0).clamp(70.0, 160.0) as u8 },
    );
    for ring_i in 0..3 {
        let rr = r * (0.47 + ring_i as f32 * 0.14);
        let n = 8;
        let span = 0.16_f32 + u.impulse * 0.34 + (u.rpm / 3000.0) * 0.10;
        for k in 0..n {
            let dir = if ring_i % 2 == 0 { 1.0 } else { -1.0 };
            let a0 = phase * dir + k as f32 * std::f32::consts::TAU / n as f32
                + ring_i as f32 * 0.31;
            let pts: Vec<Pos2> = (0..=7)
                .map(|s| {
                    let a = a0 + dir * span * s as f32 / 7.0;
                    Pos2::new(center.x + rr * a.cos(), center.y + rr * a.sin())
                })
                .collect();
            let stroke = Stroke::new(
                if k % 3 == 0 { 1.5_f32 } else { 1.0_f32 },
                if k % 3 == 0 { bright_col } else { flow_col },
            );
            p.add(Shape::dashed_line_with_offset(&pts, stroke, &[12.0], &[8.0], phase * 24.0));
        }
    }

    // 4. 270° thermal load arc (from temperature source) — segmented ramp so
    //    the ramp colour reads as a real thermal gradient, not a flat hue.
    let segs = 48;
    let heat = u.heat.clamp(0.0, 1.0);
    let lit = (segs as f32 * heat).round() as usize;
    for k in 0..segs {
        let f0 = k as f32 / segs as f32;
        let f1 = (k + 1) as f32 / segs as f32;
        let col = if k < lit {
            tk.thermal_ramp(f0.max(0.45))
        } else {
            tk.hair
        };
        let a0 = ARC_START + ARC_SWEEP * f0;
        let a1 = ARC_START + ARC_SWEEP * f1 - 0.008_f32;
        let pts = vec![
            Pos2::new(center.x + r * a0.cos(), center.y + r * a0.sin()),
            Pos2::new(center.x + r * a1.cos(), center.y + r * a1.sin()),
        ];
        p.add(Shape::line(pts, Stroke::new(if k < lit { 3.0_f32 } else { 1.0_f32 }, col)));
    }

    // 5. Second ring: actual measured duty, plus a 2 px silver "command vs
    //    measured" lag sector that immediately shows hardware write latency.
    let duty = (u.duty / 100.0_f32).clamp(0.0, 1.0);
    if duty > 0.005 {
        let pts: Vec<Pos2> = (0..=40)
            .map(|k| {
                let a = ARC_START + ARC_SWEEP * duty * k as f32 / 40.0;
                Pos2::new(center.x + (r - 7.0) * a.cos(), center.y + (r - 7.0) * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, Stroke::new(2.0_f32, tk.silver.gamma_multiply(0.72))));
    }
    // `u.impulse` carries the actual measured duty percentage here (0..100);
    // the lag sector spans the gap between commanded and measured.
    let actual_frac = (u.impulse / 100.0_f32).clamp(0.0, 1.0);
    if (duty - actual_frac).abs() > 0.01_f32 {
        let lo = duty.min(actual_frac);
        let hi = duty.max(actual_frac);
        let pts: Vec<Pos2> = (0..=16)
            .map(|k| {
                let a = ARC_START + ARC_SWEEP * (lo + (hi - lo) * k as f32 / 16.0);
                Pos2::new(center.x + (r - 12.0) * a.cos(), center.y + (r - 12.0) * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, Stroke::new(2.0_f32, tk.accent)));
    }

    // 6. Warning breathing: at most two additive circles at the core, <1% area.
    if u.warn_level > 0.01 {
        let breath = 0.5 + 0.5 * (time * 2.4).sin();
        let glow = Color32::from_rgb_additive(
            (tk.warn.r() as f32 * breath * 0.42) as u8,
            (tk.warn.g() as f32 * breath * 0.42) as u8,
            (tk.warn.b() as f32 * breath * 0.42) as u8,
        );
        p.circle_filled(center, 10.0_f32, glow);
        p.circle_filled(center, 5.0_f32, glow);
    }

    // 7. Hero: the single pure-white anchor in the whole window.
    let hero_job = theme::tracked(hero_text, hero_size, theme::Weight::Light, tk.hero, theme::track::HERO);
    let hero_galley = p.layout_job(hero_job);
    p.galley(
        Pos2::new(center.x - hero_galley.size().x / 2.0, center.y - hero_galley.size().y / 2.0 - 8.0),
        hero_galley,
        tk.hero,
    );
    let sub_job = theme::tracked(sub_text, theme::size::MICRO, theme::Weight::Medium, tk.fg_soft, 0.4);
    let sub_galley = p.layout_job(sub_job);
    p.galley(
        Pos2::new(center.x - sub_galley.size().x / 2.0, center.y + hero_size * 0.62_f32),
        sub_galley,
        tk.fg_soft,
    );

    // 8. The second and last #FFFFFF pixel block: the 8 px drag handle on the arc.
    let handle_pos = arc_pos(center, r, duty);
    p.circle_filled(handle_pos, 4.0_f32, tk.hero);
    if curve_hint || read_only {
        p.circle_stroke(handle_pos, 7.0_f32, Stroke::new(1.0_f32, tk.line_dim));
    }

    // 9. Bottom 4 Glyph status dots (one per PWM channel), 8 px each.
    let n = channels_pct.len().max(4).min(8);
    if n >= 2 {
        let gap = 16.0_f32;
        let start_x = center.x - (n - 1) as f32 * gap * 0.5;
        let y = rect.bottom() - 22.0_f32;
        for i in 0..n {
            let pct = channels_pct.get(i).copied().flatten().unwrap_or(0.0);
            let dot = Color32::lerp_to_gamma(&tk.hair, tk.silver, (pct / 100.0_f32).clamp(0.0, 1.0));
            let dot = if pulse_active { tk.silver } else { dot };
            p.circle_filled(Pos2::new(start_x + i as f32 * gap, y), 4.0_f32, dot);
        }
    }
}
