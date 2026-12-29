//! WGSL shader sources for Diting's 2D GPU rasterizer:
//! - [`QUAD_WGSL`]: instanced solid/rounded rects, linear gradients, borders,
//!   and outer/inset box shadows with active rounded clip and 2D affine inverse.
//! - [`TEXTURED_WGSL`]: nearest-sampled RGBA8 quads (images, canvases, SVG
//!   tiles, text/form tiles) with group alpha, active rounded clip, and affine.
//! - [`BLUR_WGSL`]: separable two-pass Gaussian blur for `backdrop-filter: blur()`
//!   with rounded-box replacement compositing.

pub(crate) const QUAD_WGSL: &str = r#"
struct Viewport {
    width: f32,
    height: f32,
    _pad0: f32,
    _pad1: f32,
}

struct GradientStop {
    color: vec4<f32>,
    pos: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

struct QuadInstance {
    screen_rect: vec4<f32>,
    local_rect: vec4<f32>,
    radii_top: vec4<f32>,
    radii_bot: vec4<f32>,
    color: vec4<f32>,
    clip_rect: vec4<f32>,
    clip_radii_top: vec4<f32>,
    clip_radii_bot: vec4<f32>,
    inv_xf_0: vec4<f32>,
    inv_xf_1: vec4<f32>,
    extra0: vec4<f32>,
    kind_flags: vec4<u32>,
}

@group(0) @binding(0) var<uniform> vp: Viewport;
@group(0) @binding(1) var<storage, read> instances: array<QuadInstance>;
@group(0) @binding(2) var<storage, read> stops: array<GradientStop>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) inst_idx: u32,
}

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @builtin(instance_index) iid: u32,
) -> VsOut {
    let inst = instances[iid];
    var corner = vec2<f32>(0.0, 0.0);
    switch vid {
        case 0u: { corner = vec2<f32>(inst.screen_rect.x, inst.screen_rect.y); }
        case 1u: { corner = vec2<f32>(inst.screen_rect.z, inst.screen_rect.y); }
        case 2u: { corner = vec2<f32>(inst.screen_rect.x, inst.screen_rect.w); }
        case 3u: { corner = vec2<f32>(inst.screen_rect.z, inst.screen_rect.y); }
        case 4u: { corner = vec2<f32>(inst.screen_rect.z, inst.screen_rect.w); }
        default: { corner = vec2<f32>(inst.screen_rect.x, inst.screen_rect.w); }
    }
    let ndc_x = (corner.x / vp.width) * 2.0 - 1.0;
    let ndc_y = 1.0 - (corner.y / vp.height) * 2.0;
    var out: VsOut;
    out.pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.inst_idx = iid;
    return out;
}

fn rounded_contains(
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    rtop: vec4<f32>,
    rbot: vec4<f32>,
    px: f32,
    py: f32,
) -> bool {
    if (px < rx || px >= rx + rw || py < ry || py >= ry + rh) {
        return false;
    }
    let hw = max(rw * 0.5, 0.0);
    let hh = max(rh * 0.5, 0.0);
    let rx0 = clamp(rtop.x, 0.0, hw);
    let ry0 = clamp(rtop.y, 0.0, hh);
    let rx1 = clamp(rtop.z, 0.0, hw);
    let ry1 = clamp(rtop.w, 0.0, hh);
    let rx2 = clamp(rbot.x, 0.0, hw);
    let ry2 = clamp(rbot.y, 0.0, hh);
    let rx3 = clamp(rbot.z, 0.0, hw);
    let ry3 = clamp(rbot.w, 0.0, hh);

    let c0x = rx + rx0;
    let c0y = ry + ry0;
    let c1x = rx + rw - rx1;
    let c1y = ry + ry1;
    let c2x = rx + rw - rx2;
    let c2y = ry + rh - ry2;
    let c3x = rx + rx3;
    let c3y = ry + rh - ry3;

    if (px < c0x && py < c0y) {
        if (rx0 <= 0.0 || ry0 <= 0.0) { return true; }
        let dx = (px - c0x) / rx0;
        let dy = (py - c0y) / ry0;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px > c1x && py < c1y) {
        if (rx1 <= 0.0 || ry1 <= 0.0) { return true; }
        let dx = (px - c1x) / rx1;
        let dy = (py - c1y) / ry1;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px > c2x && py > c2y) {
        if (rx2 <= 0.0 || ry2 <= 0.0) { return true; }
        let dx = (px - c2x) / rx2;
        let dy = (py - c2y) / ry2;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px < c3x && py > c3y) {
        if (rx3 <= 0.0 || ry3 <= 0.0) { return true; }
        let dx = (px - c3x) / rx3;
        let dy = (py - c3y) / ry3;
        return dx * dx + dy * dy <= 1.0;
    }
    return true;
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = abs(px) - bx;
    let qy = abs(py) - by;
    let ox = max(qx, 0.0);
    let oy = max(qy, 0.0);
    return sqrt(ox * ox + oy * oy) + min(max(qx, qy), 0.0) - r;
}

fn shadow_corner_radius(rtop: vec4<f32>, rbot: vec4<f32>, qx: f32, qy: f32) -> f32 {
    var mean: f32 = 0.0;
    if (qx < 0.0 && qy < 0.0) {
        mean = (rtop.x + rtop.y) * 0.5;
    } else if (qx >= 0.0 && qy < 0.0) {
        mean = (rtop.z + rtop.w) * 0.5;
    } else if (qx >= 0.0 && qy >= 0.0) {
        mean = (rbot.x + rbot.y) * 0.5;
    } else {
        mean = (rbot.z + rbot.w) * 0.5;
    }
    return max(mean, 0.0);
}

fn lerp_premul(a: vec4<f32>, b: vec4<f32>, k: f32) -> vec4<f32> {
    let out_a = a.a + (b.a - a.a) * k;
    if (out_a <= 1e-6) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    let pm_a = a.rgb * a.a;
    let pm_b = b.rgb * b.a;
    let pm = pm_a + (pm_b - pm_a) * k;
    return vec4<f32>(clamp(pm / out_a, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(out_a, 0.0, 1.0));
}

fn eval_gradient(offset: u32, count: u32, t_in: f32) -> vec4<f32> {
    if (count == 0u) {
        return vec4<f32>(0.0);
    }
    let first = stops[offset];
    if (count == 1u || t_in <= first.pos) {
        return first.color;
    }
    let last_idx = offset + count - 1u;
    let last = stops[last_idx];
    if (t_in >= last.pos) {
        return last.color;
    }
    var hi = offset + 1u;
    loop {
        if (hi > last_idx) {
            break;
        }
        if (stops[hi].pos > t_in) {
            break;
        }
        hi = hi + 1u;
    }
    if (hi > last_idx) {
        return last.color;
    }
    let s0 = stops[hi - 1u];
    let s1 = stops[hi];
    let span = s1.pos - s0.pos;
    if (span <= 0.0) {
        return s0.color;
    }
    let k = clamp((t_in - s0.pos) / span, 0.0, 1.0);
    return lerp_premul(s0.color, s1.color, k);
}

@fragment
fn fs_main(inp: VsOut) -> @location(0) vec4<f32> {
    let inst = instances[inp.inst_idx];
    let cx = inp.pos.x;
    let cy = inp.pos.y;
    let flags = inst.kind_flags.w;

    // Canvas-space active clip check (rect or single rounded clip).
    if (cx < inst.clip_rect.x || cx >= inst.clip_rect.z || cy < inst.clip_rect.y || cy >= inst.clip_rect.w) {
        discard;
    }
    if ((flags & 2u) != 0u) {
        let cw = inst.clip_rect.z - inst.clip_rect.x;
        let ch = inst.clip_rect.w - inst.clip_rect.y;
        if (!rounded_contains(
            inst.clip_rect.x,
            inst.clip_rect.y,
            cw,
            ch,
            inst.clip_radii_top,
            inst.clip_radii_bot,
            cx,
            cy,
        )) {
            discard;
        }
    }

    var lx = cx;
    var ly = cy;
    if ((flags & 4u) != 0u) {
        lx = inst.inv_xf_0.x * cx + inst.inv_xf_0.z * cy + inst.inv_xf_1.x;
        ly = inst.inv_xf_0.y * cx + inst.inv_xf_0.w * cy + inst.inv_xf_1.y;
    }

    let rx = inst.local_rect.x;
    let ry = inst.local_rect.y;
    let rw = inst.local_rect.z;
    let rh = inst.local_rect.w;
    let kind = inst.kind_flags.x;

    // Solid / rounded rect.
    if (kind == 0u) {
        if (!rounded_contains(rx, ry, rw, rh, inst.radii_top, inst.radii_bot, lx, ly)) {
            discard;
        }
        if (inst.color.a <= 0.0 && (flags & 8u) == 0u) {
            discard;
        }
        return inst.color;
    }

    // Linear gradient.
    if (kind == 1u) {
        if (!rounded_contains(rx, ry, rw, rh, inst.radii_top, inst.radii_bot, lx, ly)) {
            discard;
        }
        let ccx = rx + rw * 0.5;
        let ccy = ry + rh * 0.5;
        let dux = inst.extra0.x;
        let duy = inst.extra0.y;
        let glen = max(inst.extra0.z, 1.0);
        let t = clamp(((lx - ccx) * dux + (ly - ccy) * duy) / glen + 0.5, 0.0, 1.0);
        let col = eval_gradient(inst.kind_flags.y, inst.kind_flags.z, t);
        if (col.a <= 0.0) {
            discard;
        }
        return col;
    }

    // Border ring.
    if (kind == 2u) {
        if (!rounded_contains(rx, ry, rw, rh, inst.radii_top, inst.radii_bot, lx, ly)) {
            discard;
        }
        let wt = inst.extra0.x;
        let wr = inst.extra0.y;
        let wb = inst.extra0.z;
        let wl = inst.extra0.w;
        let iw = max(rw - wl - wr, 0.0);
        let ih = max(rh - wt - wb, 0.0);
        if (iw > 0.0 && ih > 0.0) {
            let ir_top = vec4<f32>(
                max(inst.radii_top.x - wl, 0.0),
                max(inst.radii_top.y - wt, 0.0),
                max(inst.radii_top.z - wr, 0.0),
                max(inst.radii_top.w - wt, 0.0),
            );
            let ir_bot = vec4<f32>(
                max(inst.radii_bot.x - wr, 0.0),
                max(inst.radii_bot.y - wb, 0.0),
                max(inst.radii_bot.z - wl, 0.0),
                max(inst.radii_bot.w - wb, 0.0),
            );
            if (rounded_contains(rx + wl, ry + wt, iw, ih, ir_top, ir_bot, lx, ly)) {
                discard;
            }
        }
        if (inst.color.a <= 0.0) {
            discard;
        }
        return inst.color;
    }

    // Box shadow (outer & inset).
    let is_inset = (flags & 1u) != 0u;
    let ehw = rw * 0.5;
    let ehh = rh * 0.5;
    let ecx = rx + ehw;
    let ecy = ry + ehh;
    let qx = lx - ecx;
    let qy = ly - ecy;
    let er = min(shadow_corner_radius(inst.radii_top, inst.radii_bot, qx, qy), min(ehw, ehh));
    let outside = sd_rounded_box(qx, qy, ehw - er, ehh - er, er) >= 0.0;
    if (outside == is_inset) {
        discard;
    }

    let sdx = inst.extra0.x;
    let sdy = inst.extra0.y;
    let feather = max(inst.extra0.z, 0.0);
    let spread = inst.extra0.w;
    let scx = ecx + sdx;
    let scy = ecy + sdy;
    var shw: f32 = 0.0;
    var shh: f32 = 0.0;
    if (is_inset) {
        shw = max(ehw - spread, 0.0);
        shh = max(ehh - spread, 0.0);
    } else {
        shw = ehw + spread;
        shh = ehh + spread;
        if (shw <= 0.0 || shh <= 0.0) {
            discard;
        }
    }
    let px = lx - scx;
    let py = ly - scy;
    let raw_sr = shadow_corner_radius(inst.radii_top, inst.radii_bot, px, py)
        + select(spread, -spread, is_inset);
    let sr = clamp(raw_sr, 0.0, max(min(shw, shh), 0.0));
    let d = sd_rounded_box(px, py, shw - sr, shh - sr, sr);
    var a: f32 = 0.0;
    if (feather > 0.0) {
        if (is_inset) {
            a = clamp(1.0 + d / feather, 0.0, 1.0);
        } else {
            a = clamp(1.0 - d / feather, 0.0, 1.0);
        }
    } else if (is_inset == (d >= 0.0)) {
        a = 1.0;
    }
    let out_a = inst.color.a * a;
    if (out_a <= 0.0) {
        discard;
    }
    return vec4<f32>(inst.color.rgb, out_a);
}
"#;

pub(crate) const TEXTURED_WGSL: &str = r#"
struct TexUniform {
    viewport: vec4<f32>,
    screen_rect: vec4<f32>,
    local_rect: vec4<f32>,
    clip_rect: vec4<f32>,
    clip_radii_top: vec4<f32>,
    clip_radii_bot: vec4<f32>,
    inv_xf_0: vec4<f32>,
    inv_xf_1: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: TexUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var corner = vec2<f32>(0.0, 0.0);
    switch vid {
        case 0u: { corner = vec2<f32>(u.screen_rect.x, u.screen_rect.y); }
        case 1u: { corner = vec2<f32>(u.screen_rect.z, u.screen_rect.y); }
        case 2u: { corner = vec2<f32>(u.screen_rect.x, u.screen_rect.w); }
        case 3u: { corner = vec2<f32>(u.screen_rect.z, u.screen_rect.y); }
        case 4u: { corner = vec2<f32>(u.screen_rect.z, u.screen_rect.w); }
        default: { corner = vec2<f32>(u.screen_rect.x, u.screen_rect.w); }
    }
    let ndc_x = (corner.x / u.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (corner.y / u.viewport.y) * 2.0;
    return vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
}

fn rounded_contains(
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    rtop: vec4<f32>,
    rbot: vec4<f32>,
    px: f32,
    py: f32,
) -> bool {
    if (px < rx || px >= rx + rw || py < ry || py >= ry + rh) {
        return false;
    }
    let hw = max(rw * 0.5, 0.0);
    let hh = max(rh * 0.5, 0.0);
    let rx0 = clamp(rtop.x, 0.0, hw);
    let ry0 = clamp(rtop.y, 0.0, hh);
    let rx1 = clamp(rtop.z, 0.0, hw);
    let ry1 = clamp(rtop.w, 0.0, hh);
    let rx2 = clamp(rbot.x, 0.0, hw);
    let ry2 = clamp(rbot.y, 0.0, hh);
    let rx3 = clamp(rbot.z, 0.0, hw);
    let ry3 = clamp(rbot.w, 0.0, hh);

    let c0x = rx + rx0;
    let c0y = ry + ry0;
    let c1x = rx + rw - rx1;
    let c1y = ry + ry1;
    let c2x = rx + rw - rx2;
    let c2y = ry + rh - ry2;
    let c3x = rx + rx3;
    let c3y = ry + rh - ry3;

    if (px < c0x && py < c0y) {
        if (rx0 <= 0.0 || ry0 <= 0.0) { return true; }
        let dx = (px - c0x) / rx0;
        let dy = (py - c0y) / ry0;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px > c1x && py < c1y) {
        if (rx1 <= 0.0 || ry1 <= 0.0) { return true; }
        let dx = (px - c1x) / rx1;
        let dy = (py - c1y) / ry1;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px > c2x && py > c2y) {
        if (rx2 <= 0.0 || ry2 <= 0.0) { return true; }
        let dx = (px - c2x) / rx2;
        let dy = (py - c2y) / ry2;
        return dx * dx + dy * dy <= 1.0;
    }
    if (px < c3x && py > c3y) {
        if (rx3 <= 0.0 || ry3 <= 0.0) { return true; }
        let dx = (px - c3x) / rx3;
        let dy = (py - c3y) / ry3;
        return dx * dx + dy * dy <= 1.0;
    }
    return true;
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let cx = pos.x;
    let cy = pos.y;
    let flags = u32(u.viewport.w + 0.5);

    if (cx < u.clip_rect.x || cx >= u.clip_rect.z || cy < u.clip_rect.y || cy >= u.clip_rect.w) {
        discard;
    }
    if ((flags & 1u) != 0u) {
        let cw = u.clip_rect.z - u.clip_rect.x;
        let ch = u.clip_rect.w - u.clip_rect.y;
        if (!rounded_contains(
            u.clip_rect.x,
            u.clip_rect.y,
            cw,
            ch,
            u.clip_radii_top,
            u.clip_radii_bot,
            cx,
            cy,
        )) {
            discard;
        }
    }

    var lx = cx;
    var ly = cy;
    if ((flags & 2u) != 0u) {
        lx = u.inv_xf_0.x * cx + u.inv_xf_0.z * cy + u.inv_xf_1.x;
        ly = u.inv_xf_0.y * cx + u.inv_xf_0.w * cy + u.inv_xf_1.y;
    }

    let uv_x = (lx - u.local_rect.x) / u.local_rect.z;
    let uv_y = (ly - u.local_rect.y) / u.local_rect.w;
    if (uv_x < 0.0 || uv_x >= 1.0 || uv_y < 0.0 || uv_y >= 1.0) {
        discard;
    }
    let texel = textureSampleLevel(src_tex, src_sampler, vec2<f32>(uv_x, uv_y), 0.0);
    let out_a = texel.a * u.viewport.z;
    if (out_a <= 0.0) {
        discard;
    }
    var rgb = texel.rgb;
    if ((flags & 4u) != 0u && texel.a > 1e-5) {
        rgb = clamp(texel.rgb / texel.a, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return vec4<f32>(rgb, out_a);
}
"#;

pub(crate) const BLUR_WGSL: &str = r#"
struct BlurUniform {
    viewport: vec4<f32>,
    dst_rect: vec4<f32>,
    box_rect: vec4<f32>,
    radii_top: vec4<f32>,
    radii_bot: vec4<f32>,
    clip_rect: vec4<f32>,
    clip_radii_top: vec4<f32>,
    clip_radii_bot: vec4<f32>,
    params: vec4<f32>,
    params2: vec4<f32>,
    src_bounds: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: BlurUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var corner = vec2<f32>(0.0, 0.0);
    switch vid {
        case 0u: { corner = vec2<f32>(u.dst_rect.x, u.dst_rect.y); }
        case 1u: { corner = vec2<f32>(u.dst_rect.z, u.dst_rect.y); }
        case 2u: { corner = vec2<f32>(u.dst_rect.x, u.dst_rect.w); }
        case 3u: { corner = vec2<f32>(u.dst_rect.z, u.dst_rect.y); }
        case 4u: { corner = vec2<f32>(u.dst_rect.z, u.dst_rect.w); }
        default: { corner = vec2<f32>(u.dst_rect.x, u.dst_rect.w); }
    }
    let ndc_x = (corner.x / u.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (corner.y / u.viewport.y) * 2.0;
    return vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = abs(px) - bx;
    let qy = abs(py) - by;
    let ox = max(qx, 0.0);
    let oy = max(qy, 0.0);
    return sqrt(ox * ox + oy * oy) + min(max(qx, qy), 0.0) - r;
}

fn shadow_corner_radius(rtop: vec4<f32>, rbot: vec4<f32>, qx: f32, qy: f32) -> f32 {
    var mean: f32 = 0.0;
    if (qx < 0.0 && qy < 0.0) {
        mean = (rtop.x + rtop.y) * 0.5;
    } else if (qx >= 0.0 && qy < 0.0) {
        mean = (rtop.z + rtop.w) * 0.5;
    } else if (qx >= 0.0 && qy >= 0.0) {
        mean = (rbot.x + rbot.y) * 0.5;
    } else {
        mean = (rbot.z + rbot.w) * 0.5;
    }
    return max(mean, 0.0);
}

fn sample_clamped(px_coord: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, inv_tex: vec2<f32>) -> vec4<f32> {
    let uv = clamp(px_coord, lo, hi) * inv_tex;
    let s = textureSampleLevel(src_tex, src_sampler, uv, 0.0);
    return vec4<f32>(s.rgb * s.a, s.a);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let flags = u32(u.params2.z + 0.5);
    let apply_box_clip = (flags & 1u) != 0u;
    if (apply_box_clip) {
        let cx = pos.x;
        let cy = pos.y;
        if (cx < u.clip_rect.x || cx >= u.clip_rect.z || cy < u.clip_rect.y || cy >= u.clip_rect.w) {
            discard;
        }
        let hw = u.box_rect.z * 0.5;
        let hh = u.box_rect.w * 0.5;
        let px = cx - (u.box_rect.x + hw);
        let py = cy - (u.box_rect.y + hh);
        let r = min(shadow_corner_radius(u.radii_top, u.radii_bot, px, py), min(hw, hh));
        if (sd_rounded_box(px, py, hw - r, hh - r, r) > 0.0) {
            discard;
        }
    }

    let sigma = max(u.params.z, 0.5);
    let radius = i32(clamp(u.params2.y, 1.0, 48.0));
    let dir = vec2<f32>(u.params.x, u.params.y);
    let src_origin = vec2<f32>(u.params.w, u.params2.x);
    let inv_tex = vec2<f32>(1.0 / max(u.viewport.z, 1.0), 1.0 / max(u.viewport.w, 1.0));
    let lo = vec2<f32>(0.5, 0.5);
    let hi = max(vec2<f32>(u.src_bounds.x - 0.5, u.src_bounds.y - 0.5), lo);
    let sample_scale = select(u.src_bounds.z, 1.0, u.src_bounds.z <= 0.0);
    let base_px = (pos.xy - src_origin) * sample_scale;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);

    // Hardware bilinear-paired symmetric Gaussian blur: pairs adjacent taps
    // (k, k+1) at weighted fractional offset k + w2/(w1+w2), cutting texture
    // fetches and exp() evaluations in half while preserving Gaussian accuracy.
    var acc = sample_clamped(base_px, lo, hi, inv_tex);
    var wsum: f32 = 1.0;
    var k: i32 = 1;
    loop {
        if (k > radius) {
            break;
        }
        let fk = f32(k);
        let w1 = exp(-(fk * fk) * inv_2s2);
        if (k + 1 <= radius) {
            let fk2 = fk + 1.0;
            let w2 = exp(-(fk2 * fk2) * inv_2s2);
            let w = w1 + w2;
            let off = fk + w2 / max(w, 1e-6);
            let delta = dir * off;
            acc = acc + (sample_clamped(base_px + delta, lo, hi, inv_tex)
                + sample_clamped(base_px - delta, lo, hi, inv_tex)) * w;
            wsum = wsum + 2.0 * w;
        } else {
            let delta = dir * fk;
            acc = acc + (sample_clamped(base_px + delta, lo, hi, inv_tex)
                + sample_clamped(base_px - delta, lo, hi, inv_tex)) * w1;
            wsum = wsum + 2.0 * w1;
        }
        k = k + 2;
    }
    let premul = acc / max(wsum, 1e-6);
    if (premul.a <= 1e-6) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    return vec4<f32>(clamp(premul.rgb / premul.a, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(premul.a, 0.0, 1.0));
}
"#;

pub(crate) const DOWNSAMPLE_WGSL: &str = r#"
struct DownsampleUniform {
    viewport: vec4<f32>,
    dst_and_src: vec4<f32>,
    src_size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: DownsampleUniform;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(1) @binding(1) var src_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var corner = vec2<f32>(0.0, 0.0);
    let dw = u.dst_and_src.x;
    let dh = u.dst_and_src.y;
    switch vid {
        case 0u: { corner = vec2<f32>(0.0, 0.0); }
        case 1u: { corner = vec2<f32>(dw, 0.0); }
        case 2u: { corner = vec2<f32>(0.0, dh); }
        case 3u: { corner = vec2<f32>(dw, 0.0); }
        case 4u: { corner = vec2<f32>(dw, dh); }
        default: { corner = vec2<f32>(0.0, dh); }
    }
    let ndc_x = (corner.x / u.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - (corner.y / u.viewport.y) * 2.0;
    return vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
}

fn fetch_premul(px: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, inv_src: vec2<f32>) -> vec4<f32> {
    let uv = clamp(px, lo, hi) * inv_src;
    let s = textureSampleLevel(src_tex, src_sampler, uv, 0.0);
    return vec4<f32>(s.rgb * s.a, s.a);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let src_origin = vec2<f32>(u.dst_and_src.z, u.dst_and_src.w);
    let inv_src = vec2<f32>(1.0 / max(u.viewport.z, 1.0), 1.0 / max(u.viewport.w, 1.0));
    let lo = src_origin + vec2<f32>(0.5, 0.5);
    let hi = max(src_origin + vec2<f32>(u.src_size.x - 0.5, u.src_size.y - 0.5), lo);
    let c = src_origin + pos.xy * 2.0;
    let acc = (
        fetch_premul(c + vec2<f32>(-0.5, -0.5), lo, hi, inv_src)
        + fetch_premul(c + vec2<f32>(0.5, -0.5), lo, hi, inv_src)
        + fetch_premul(c + vec2<f32>(-0.5, 0.5), lo, hi, inv_src)
        + fetch_premul(c + vec2<f32>(0.5, 0.5), lo, hi, inv_src)
    ) * 0.25;
    if (acc.a <= 1e-6) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    return vec4<f32>(clamp(acc.rgb / acc.a, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(acc.a, 0.0, 1.0));
}
"#;

/// Fullscreen-triangle RGBA8 -> XRGB8888 (`Bgra8Unorm` with opaque `X = 1.0`)
/// present blit used for zero-copy Vulkan DMA-BUF scanout (`DRM_FORMAT_XRGB8888`).
pub(crate) const PRESENT_BLIT_WGSL: &str = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@fragment
fn fs_main(inp: VsOut) -> @location(0) vec4<f32> {
    let c = textureSampleLevel(src_tex, src_sampler, inp.uv, 0.0);
    return vec4<f32>(c.rgb, 1.0);
}
"#;
