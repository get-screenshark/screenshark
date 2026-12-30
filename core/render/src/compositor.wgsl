// Per-pixel compositor. All rects are (x, y, w, h) in output pixels.
//
// Mip-mapped images are sampled with implicit screen-space derivatives, as a GPU would for any
// smooth texture lookup. Those samples sit inside loops and branches,
// so the derivative-uniformity diagnostic is turned off; the coordinates themselves are smooth
// functions of the pixel position everywhere they are used.
diagnostic(off, derivative_uniformity);

struct Params {
    // output w, h, motion-blur sample count, background blur mix
    output: vec4<f32>,
    screen_rect: vec4<f32>,
    previous_screen_rect: vec4<f32>,
    background_rect: vec4<f32>,
    previous_background_rect: vec4<f32>,
    // corner radius, screen opacity, shadow opacity, shadow blur
    screen_style: vec4<f32>,
    // shadow offset xy, directional (0/1), inset width
    shadow: vec4<f32>,
    // inset colour rgb, opacity
    border_color: vec4<f32>,
    // inset plate offset xy, shadow direction xy (unit)
    inset: vec4<f32>,
    screen_uv: vec4<f32>,
    highlight: vec4<f32>,
    // highlight opacity, blur mask count, click effect (0 none, 1 ripple, 2 pulse), click count
    effects: vec4<f32>,
    blur_masks: array<vec4<f32>, 4>,
    // x, y, age, unused
    clicks: array<vec4<f32>, 3>,
    // center xy, radius, magnification
    loupe: vec4<f32>,
    // amount, device on, silhouette width, overlay on
    flags: vec4<f32>,
    device_insets: vec4<f32>,
    // hotspot xy, previous hotspot xy
    cursor_hot: vec4<f32>,
    // size xy, anchor xy
    cursor_shape: vec4<f32>,
    // rotation, opacity, cursor on, fade-out blur radius (output pixels)
    cursor_misc: vec4<f32>,
    camera_rect: vec4<f32>,
    // corner radius, opacity, mirror, shadow opacity
    camera_a: vec4<f32>,
    // cutout, cutout softness, lut intensity, sharpen
    camera_b: vec4<f32>,
    // focus xy, fill scale xy
    camera_c: vec4<f32>,
    // camera image size xy, lut size, camera on
    camera_d: vec4<f32>,
    // shadow offset xy, shadow blur, cut-out edge inset
    camera_e: vec4<f32>,
    // each blur mask's opacity
    mask_opacity: vec4<f32>,
    // corner radius (output pixels), unused
    mask_style: vec4<f32>,
    // the part of the camera image shown: x, y, w, h (normalized)
    camera_crop: vec4<f32>,
    // the cursor a frame earlier: size as a multiple of now's, rotation, unused, unused
    cursor_prev: vec4<f32>,
}

@group(0) @binding(0) var<uniform> P: Params;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var mip_sampler: sampler;
@group(0) @binding(3) var lut_sampler: sampler;
@group(0) @binding(4) var bg_sharp: texture_2d<f32>;
@group(0) @binding(5) var bg_blurred: texture_2d<f32>;
@group(0) @binding(6) var screen_tex: texture_2d<f32>;
@group(0) @binding(7) var screen_blurred: texture_2d<f32>;
@group(0) @binding(8) var cursor_tex: texture_2d<f32>;
@group(0) @binding(9) var camera_tex: texture_2d<f32>;
@group(0) @binding(10) var matte_tex: texture_2d<f32>;
@group(0) @binding(11) var lut_tex: texture_3d<f32>;
@group(0) @binding(12) var overlay_tex: texture_2d<f32>;
@group(0) @binding(13) var device_art: texture_2d<f32>;
@group(0) @binding(14) var silhouette_tex: texture_2d<f32>;

const AA: f32 = 1.5;
const BEVEL: f32 = 0.2;
const ABERRATION: f32 = 0.5;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index & 2u) * 2 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

// ---------------------------------------------------------------------------------------------
// Helpers

fn sstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn sd_round_rect(p: vec2<f32>, r: vec4<f32>, radius: f32) -> f32 {
    let c = r.xy + r.zw * 0.5;
    let q = abs(p - c) - r.zw * 0.5 + vec2<f32>(radius);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn sd_squircle(p: vec2<f32>, r: vec4<f32>, radius: f32) -> f32 {
    let h = r.zw * 0.5;
    let big_r = min(min(h.x, h.y), radius * 2.0);
    if (big_r < 0.5) {
        return sd_round_rect(p, r, 0.0);
    }
    let q = abs(p - (r.xy + h)) - h + vec2<f32>(big_r);
    let m = max(q, vec2<f32>(0.0)) / big_r;
    let s = pow(m.x, 3.2) + pow(m.y, 3.2);
    var corner = 0.0;
    if (s > 0.0) {
        corner = pow(s, 1.0 / 3.2) * big_r;
    }
    return corner + min(max(q.x, q.y), 0.0) - big_r;
}

// Classic shadow of the rounded rect `r` shifted by `off`: blurred symmetrically about the
// shifted edge by `blur` pixels, then eased in.
fn classic_shadow(p: vec2<f32>, r: vec4<f32>, radius: f32, off: vec2<f32>, blur: f32) -> f32 {
    let b = max(blur, 1.0);
    let c = sstep(b, -b, sd_squircle(p - off, r, radius));
    return sstep(0.0, 0.75, c);
}

// Directional shadow of the rounded rect `r`, lit by a round light of radius
// max(2.5 × blur, 4) at `light`: six samples toward the light, each a disk whose size grows
// with distance (penumbra), fading out over max(6 × |offset|, 40) pixels.
fn directional_shadow(
    p: vec2<f32>,
    r: vec4<f32>,
    radius: f32,
    light: vec2<f32>,
    blur: f32,
    offset_len: f32,
) -> f32 {
    let falloff = max(offset_len * 6.0, 40.0);
    if (sd_squircle(p, r, radius) > falloff) {
        return 0.0;
    }
    let light_radius = max(blur * 2.5, 4.0);
    let to_light = light - p;
    let dist = max(length(to_light), 1.0);
    let dir = to_light / dist;
    var shadow = 0.0;
    var prev = 0.0;
    for (var i = 0; i < 6; i = i + 1) {
        let along = 0.1 + 0.75 * f32(i) / 5.0;
        let d = falloff * along * along;
        let rr = max(max(d * light_radius / dist, (d - prev) * 1.5), AA);
        let coverage = sstep(rr, -rr, sd_squircle(p + dir * d, r, radius));
        let fade = 1.0 - along * along;
        shadow = max(shadow, coverage * fade * fade);
        prev = d;
    }
    return shadow;
}

fn in_rect(p: vec2<f32>, r: vec4<f32>) -> bool {
    return p.x >= r.x && p.x <= r.x + r.z && p.y >= r.y && p.y <= r.y + r.w;
}

fn inside01(p: vec2<f32>) -> bool {
    return p.x >= 0.0 && p.x <= 1.0 && p.y >= 0.0 && p.y <= 1.0;
}

fn to_linear1(c0: f32) -> f32 {
    let c = clamp(c0, 0.0, 1.0);
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(to_linear1(c.r), to_linear1(c.g), to_linear1(c.b));
}

fn to_srgb1(c0: f32) -> f32 {
    let c = clamp(c0, 0.0, 1.0);
    if (c <= 0.0031308) {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(to_srgb1(c.r), to_srgb1(c.g), to_srgb1(c.b));
}

fn linear_premul(c: vec4<f32>) -> vec4<f32> {
    if (c.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(to_linear(c.rgb / c.a) * c.a, c.a);
}

fn over(top: vec4<f32>, bottom: vec4<f32>) -> vec4<f32> {
    return top + bottom * (1.0 - top.a);
}

// Trilinear sample of a mipped texture, level from screen-space derivatives.
fn sample_mip(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    return textureSample(t, mip_sampler, uv);
}

fn sample_linear(t: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t, linear_sampler, uv, 0.0);
}

// Silhouette: explicit level of detail, transparent black outside 0…1 (bilinear border).
fn silhouette_alpha(uv: vec2<f32>, lod: f32) -> f32 {
    let level0 = floor(lod);
    let frac_l = lod - level0;
    let a = silhouette_level(uv, level0);
    let b = silhouette_level(uv, level0 + 1.0);
    return mix(a, b, frac_l);
}

fn silhouette_level(uv: vec2<f32>, level_f: f32) -> f32 {
    let levels = i32(textureNumLevels(silhouette_tex));
    let level = min(i32(level_f), levels - 1);
    let dims = vec2<i32>(textureDimensions(silhouette_tex, level));
    let st = uv * vec2<f32>(dims) - 0.5;
    let base = floor(st);
    let f = st - base;
    let i0 = vec2<i32>(base);
    var acc = 0.0;
    for (var j = 0; j < 2; j = j + 1) {
        for (var i = 0; i < 2; i = i + 1) {
            let q = i0 + vec2<i32>(i, j);
            var a = 0.0;
            if (q.x >= 0 && q.y >= 0 && q.x < dims.x && q.y < dims.y) {
                a = textureLoad(silhouette_tex, q, level).a;
            }
            let wx = select(1.0 - f.x, f.x, i == 1);
            let wy = select(1.0 - f.y, f.y, j == 1);
            acc = acc + a * wx * wy;
        }
    }
    return acc;
}

fn device_rect(r: vec4<f32>) -> vec4<f32> {
    let ins = P.device_insets;
    return vec4<f32>(r.xy - ins.xy * r.zw, ins.zw * r.zw);
}

// ---------------------------------------------------------------------------------------------
// Stage colour at a point.

// ---------------------------------------------------------------------------------------------
// Camera helpers.

// Where output pixel `p` samples the camera image: filled around the focus point, mirrored.
fn camera_uv(p: vec2<f32>) -> vec2<f32> {
    let r = P.camera_rect;
    let local = (p - r.xy) / r.zw;
    let scale = P.camera_c.zw;
    let half_scale = scale / 2.0;
    let center = clamp(P.camera_c.xy, half_scale, vec2<f32>(1.0) - half_scale);
    var uv = (local - 0.5) * scale + center;
    if (P.camera_a.z > 0.5) {
        uv.x = 1.0 - uv.x;
    }
    // Within the crop.
    return P.camera_crop.xy + uv * P.camera_crop.zw;
}

// Cut-out coverage for a matte value: a band of the edge softness around 0.5.
fn matte_alpha(m: f32) -> f32 {
    let soft = max(P.camera_b.y, 0.02);
    return sstep(0.5 - soft / 2.0, 0.5 + soft / 2.0, m);
}

// The cut-out person's shadow at `q` (already shifted by the offset): the silhouette averaged
// over a 3 × 3 grid spread by the blur.
fn cutout_shadow(q: vec2<f32>, blur: f32) -> f32 {
    let r = P.camera_rect;
    let spread = blur * 0.5;
    var sum = 0.0;
    for (var j = -1; j <= 1; j = j + 1) {
        for (var i = -1; i <= 1; i = i + 1) {
            let o = q + vec2<f32>(f32(i), f32(j)) * spread;
            let inside = sstep(AA, -AA, sd_round_rect(o, r, 0.0));
            if (inside > 0.0) {
                sum = sum + inside * matte_alpha(sample_linear(matte_tex, camera_uv(o)).r);
            }
        }
    }
    return sum / 9.0;
}

// The cursor image at `cuv` (0…1 over its rect, `size` output pixels), softened by `blur`
// output pixels: a Gaussian (σ = blur / 2) of 16 taps on a golden-angle spiral, along the
// cursor's own axes.
fn cursor_sample(cuv: vec2<f32>, size: vec2<f32>, blur: f32) -> vec4<f32> {
    if (blur < 0.5) {
        if (!inside01(cuv)) {
            return vec4<f32>(0.0);
        }
        let img = sample_linear(cursor_tex, cuv);
        return vec4<f32>(to_linear(img.rgb) * img.a, img.a);
    }
    var acc = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = 0; i < 16; i = i + 1) {
        let r = sqrt((f32(i) + 0.5) / 16.0) * blur;
        let a = f32(i) * 2.39996323;
        let w = exp(-2.0 * (r / blur) * (r / blur));
        let q = cuv + vec2<f32>(cos(a), sin(a)) * r / size;
        if (inside01(q)) {
            let img = sample_linear(cursor_tex, q);
            acc = acc + vec4<f32>(to_linear(img.rgb) * img.a, img.a) * w;
        }
        total = total + w;
    }
    return acc / total;
}

// `cf` is how far the motion-blur sample is from a frame ago (0) to now (1).
fn stage(p: vec2<f32>, R: vec4<f32>, BG: vec4<f32>, hot: vec2<f32>, cf: f32) -> vec4<f32> {
    let radius = P.screen_style.x;
    let opacity = P.screen_style.y;
    let shadow_opacity = P.screen_style.z;
    let blur = P.screen_style.w;
    let off = P.shadow.xy;
    let device_on = P.flags.y > 0.5;

    let D = device_rect(R);

    // 3.
    let d = sd_squircle(p, R, radius);
    let cover = sstep(AA, -AA, d) * opacity;

    // Where the screen covers the pixel completely, step 5 replaces the background, shadow and
    // border with the screen colour, so they are only computed where some of them shows.
    var col = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (cover < 1.0) {
        // 1. Background.
        let buv = clamp((p - BG.xy) / BG.zw, vec2<f32>(0.0), vec2<f32>(1.0));
        let bgc = mix(sample_linear(bg_sharp, buv), sample_linear(bg_blurred, buv), P.output.w);
        col = vec4<f32>(to_linear(bgc.rgb), 1.0);

        // 2. Shadow.
        var mask = 0.0;
        if (device_on) {
            let suv = (p - off * 0.6 - D.xy) / D.zw;
            let texel = D.z / P.flags.z;
            let lod = log2(max(blur * 0.35 / texel, 1.0));
            mask = silhouette_alpha(suv, lod);
        } else if (shadow_opacity > 0.0 && P.shadow.z < 0.5) {
            mask = classic_shadow(p, R, radius, off, blur);
        } else if (shadow_opacity > 0.0) {
            // The light sits up-stream of the shadow direction, 0.75 of the frame's diagonal
            // from its centre.
            let frame = P.output.xy;
            let light = frame * 0.5 - P.inset.zw * 0.75 * length(frame);
            mask = directional_shadow(p, R, radius, light, blur, length(off));
        }
        col = vec4<f32>(col.rgb * (1.0 - shadow_opacity * mask * opacity), col.a);

        // 4. Inset: the screen's rect grown by its width on every side, same corner radius,
        // shifted by the inset position; under the screen, over the shadow.
        let bw = P.shadow.w;
        if (bw > 0.0) {
            let plate = vec4<f32>(R.xy - vec2<f32>(bw) + P.inset.xy, R.zw + vec2<f32>(2.0 * bw));
            let band = sstep(AA, -AA, sd_squircle(p, plate, radius)) * P.border_color.a * opacity;
            col = vec4<f32>(mix(col.rgb, to_linear(P.border_color.rgb), band), col.a);
        }
    }

    // 5. Screen.
    if (cover > 0.0) {
        let local = (p - R.xy) / R.zw;
        let effect = i32(P.effects.z + 0.5);
        let click_count = i32(P.effects.w + 0.5);

        // Ripple (1 s): a ring leaving the click that pushes the image outward with a damped
        // bounce and splits its colours, calm right at the click.
        var warp = vec2<f32>(0.0);
        var split = vec2<f32>(0.0);
        if (effect == 1) {
            for (var i = 0; i < click_count; i = i + 1) {
                let ck = P.clicks[i];
                let age = ck.z;
                if (age >= 1.0) {
                    continue;
                }
                let c = R.xy + ck.xy * R.zw;
                let rel = p - c;
                let dist = length(rel);
                let pull = 0.04 * R.z;
                let ring = pull + age * R.z * 0.2;
                let width = R.z * 0.05;
                let u = (dist - ring) / width;
                if (abs(u) > 3.0 || dist < 1e-3) {
                    continue;
                }
                let profile = exp(-4.0 * u * u);
                let bounce = exp(-3.0 * age) * sin(9.4 * age);
                var calm = 1.0;
                if (pull > 0.5) {
                    calm = sstep(0.35 * pull, pull, dist);
                }
                let dir = rel / dist;
                warp = warp + dir * (bounce * profile * R.z * 0.015 * calm);
                split = split
                    + dir * (abs(bounce) * profile * (1.0 - profile) * 4.0 * R.z * 0.004 * calm);
            }
        }

        let uv0 = P.screen_uv.xy;
        let uvsize = P.screen_uv.zw;
        let uv = uv0 + ((p - warp - R.xy) / R.zw) * uvsize;
        var sc = sample_mip(screen_tex, uv);
        if (dot(split, split) > 1e-6) {
            let uv_r = uv0 + ((p - warp + split - R.xy) / R.zw) * uvsize;
            let uv_b = uv0 + ((p - warp - split - R.xy) / R.zw) * uvsize;
            sc = vec4<f32>(sample_mip(screen_tex, uv_r).r, sc.g, sample_mip(screen_tex, uv_b).b, sc.a);
        }
        // Masks are rounded (16 recording points) with anti-aliased edges. A sensitive-data
        // mask covers its area with a smooth blend of its four quarters' average colours
        // (Screen Studio's 2 × 2 cover), read from the recording's mip levels.
        let mask_radius = P.mask_style.x;
        let mask_count = i32(P.effects.y + 0.5);
        let dims = vec2<f32>(textureDimensions(screen_tex));
        for (var i = 0; i < mask_count; i = i + 1) {
            let m = P.blur_masks[i];
            let mr = vec4<f32>(R.xy + m.xy * R.zw, m.zw * R.zw);
            let inside = (1.0 - sstep(-AA * 0.5, AA * 0.5, sd_round_rect(p, mr, mask_radius)))
                * P.mask_opacity[i];
            if (inside > 0.0) {
                let m_uv = uv0 + m.xy * uvsize;
                let m_size = m.zw * uvsize;
                let quarter = max(m_size.x * dims.x, m_size.y * dims.y) * 0.5;
                let lod = log2(max(quarter, 1.0));
                let q00 = textureSampleLevel(screen_tex, mip_sampler, m_uv + m_size * vec2<f32>(0.25, 0.25), lod);
                let q10 = textureSampleLevel(screen_tex, mip_sampler, m_uv + m_size * vec2<f32>(0.75, 0.25), lod);
                let q01 = textureSampleLevel(screen_tex, mip_sampler, m_uv + m_size * vec2<f32>(0.25, 0.75), lod);
                let q11 = textureSampleLevel(screen_tex, mip_sampler, m_uv + m_size * vec2<f32>(0.75, 0.75), lod);
                let f = clamp((p - mr.xy) / max(mr.zw, vec2<f32>(1e-3)), vec2<f32>(0.0), vec2<f32>(1.0));
                let cover = mix(mix(q00, q10, f.x), mix(q01, q11, f.x), f.y);
                sc = mix(sc, vec4<f32>(cover.rgb, 1.0), inside);
            }
        }
        sc = vec4<f32>(to_linear(sc.rgb), 1.0);
        // Highlight: everything outside the area is dimmed by the mask's opacity.
        let highlight_opacity = P.effects.x;
        if (highlight_opacity > 0.0) {
            let h = P.highlight;
            let hr = vec4<f32>(R.xy + h.xy * R.zw, h.zw * R.zw);
            let outside = sstep(-AA * 0.5, AA * 0.5, sd_round_rect(p, hr, mask_radius));
            sc = vec4<f32>(sc.rgb * (1.0 - highlight_opacity * outside), 1.0);
        }

        // Circle (pulse), under the cursor.
        if (effect == 2) {
            var acc = vec4<f32>(0.0);
            for (var i = 0; i < click_count; i = i + 1) {
                let ck = P.clicks[i];
                let t = ck.z / 0.45;
                if (t >= 1.0) {
                    continue;
                }
                let inv = 1.0 - t;
                let radius_c = R.z * (0.002 + 0.028 * (1.0 - inv * inv * inv));
                let fade = sstep(0.0, 0.15, t) * (1.0 - sstep(0.15, 0.9, t));
                let dist = length(p - (R.xy + ck.xy * R.zw));
                let fill = 1.0 - sstep(radius_c - AA, radius_c + AA, dist);
                let rim_w = R.z * 0.0007;
                let rim = (1.0 - sstep(rim_w, rim_w + AA, abs(dist - radius_c))) * 0.5;
                let a = (rim + fill * (1.0 - rim)) * 0.6 * fade;
                let rgb = 0.7569 * fill * (1.0 - rim) * 0.6 * fade;
                acc = over(vec4<f32>(vec3<f32>(rgb), a), acc);
            }
            sc = over(acc, sc);
        }

        // Cursor.
        if (P.cursor_misc.z > 0.5) {
            let size = P.cursor_shape.xy * R.zw * mix(P.cursor_prev.x, 1.0, cf);
            let h = R.xy + hot * R.zw;
            let v = p - h;
            let th = mix(P.cursor_prev.y, P.cursor_misc.x, cf);
            let ct = cos(th);
            let st = sin(th);
            let r = vec2<f32>(ct * v.x + st * v.y, -st * v.x + ct * v.y);
            let cuv = (r + P.cursor_shape.zw * size) / size;
            let blur = P.cursor_misc.w;
            let margin = 2.0 * blur / size;
            if (all(cuv > -margin) && all(cuv < vec2<f32>(1.0) + margin)) {
                sc = over(cursor_sample(cuv, size, blur) * P.cursor_misc.y, sc);
            }
        }

        col = mix(col, sc, cover);
    }

    // 6. Device art.
    if (device_on) {
        let duv = (p - D.xy) / D.zw;
        if (inside01(duv)) {
            let art = sample_mip(device_art, duv);
            col = over(linear_premul(art) * opacity, col);
        }
    }
    return col;
}

// ---------------------------------------------------------------------------------------------
// Whole pixel

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = pos.xy;
    let out_size = P.output.xy;
    let samples = i32(P.output.z + 0.5);

    // 1. Motion blur.
    var col = vec4<f32>(0.0);
    for (var i = 0; i < samples; i = i + 1) {
        var f = 1.0;
        if (samples > 1) {
            f = (f32(i) + 0.5) / f32(samples);
        }
        let R = mix(P.previous_screen_rect, P.screen_rect, f);
        let BG = mix(P.previous_background_rect, P.background_rect, f);
        let hot = mix(P.cursor_hot.zw, P.cursor_hot.xy, f);
        col = col + stage(p, R, BG, hot, f);
    }
    col = col / f32(samples);

    // 2. Loupe.
    let amount = P.flags.x;
    if (amount > 0.005) {
        let c = P.loupe.xy;
        let radius = P.loupe.z * (0.6 + 0.4 * amount);
        let rel = p - c;
        let d = length(rel);
        let sd = length(p - c - vec2<f32>(0.0, radius * 0.05));
        let shadow = (1.0 - sstep(0.92 * radius, 1.18 * radius, sd)) * 0.35 * amount;
        col = vec4<f32>(col.rgb * (1.0 - shadow * step(radius - AA, d)), col.a);
        let cover = sstep(radius + AA, radius - AA, d) * amount;
        if (cover > 0.0) {
            let r01 = d / max(radius, 1.0);
            let edge = sstep(1.0 - BEVEL, 1.0, r01);
            let mag = mix(1.0, P.loupe.w, amount);
            let lens = (1.0 / mag) * (1.0 - 0.18 * edge * edge);
            let ab = 0.012 * ABERRATION * edge;
            let R = P.screen_rect;
            let BG = P.background_rect;
            let hot = P.cursor_hot.xy;
            var glass = vec3<f32>(
                stage(c + rel * lens * (1.0 + ab), R, BG, hot, 1.0).r,
                stage(c + rel * lens, R, BG, hot, 1.0).g,
                stage(c + rel * lens * (1.0 - ab), R, BG, hot, 1.0).b,
            );
            let n = rel / max(d, 1.0);
            let shine = edge * edge * (0.18 + 0.22 * max(0.0, -n.y));
            glass = mix(glass, vec3<f32>(1.0), shine);
            let ring = 1.0 - sstep(0.0, 2.0, abs(d - radius + 1.0));
            glass = mix(glass, vec3<f32>(1.0), ring * 0.35);
            col = vec4<f32>(mix(col.rgb, glass, cover), col.a);
        }
    }

    // 3. Camera.
    if (P.camera_d.w > 0.5) {
        let r = P.camera_rect;
        let rad = P.camera_a.x;
        let op = P.camera_a.y;
        let cut = P.camera_b.x;
        // The frame's shadow, sized for the camera; a cut-out casts its silhouette.
        let sh_op = P.camera_a.w;
        let off = P.camera_e.xy;
        let sblur = max(P.camera_e.z, 1.0);
        let reach = 2.0 * sblur + max(length(off) * 7.0, 40.0);
        if (sh_op > 0.0 && op > 0.0 && sd_round_rect(p, r, rad) < reach) {
            var box = 0.0;
            if (cut < 1.0) {
                if (P.shadow.z < 0.5) {
                    box = classic_shadow(p, r, rad, off, sblur);
                } else {
                    let frame = P.output.xy;
                    let light = frame * 0.5 - P.inset.zw * 0.75 * length(frame);
                    box = directional_shadow(p, r, rad, light, sblur, length(off));
                }
            }
            var figure = 0.0;
            if (cut > 0.0) {
                figure = cutout_shadow(p - off, sblur);
            }
            let mask = mix(box, figure, cut);
            col = vec4<f32>(col.rgb * (1.0 - sh_op * mask * op), col.a);
        }
        var cover = sstep(AA, -AA, sd_round_rect(p, r, rad)) * op;
        if (cover > 0.0) {
            let uv = camera_uv(p);
            var cc = sample_linear(camera_tex, uv);
            let sharpen = P.camera_b.w;
            if (sharpen > 0.0) {
                let px = vec2<f32>(1.0) / P.camera_d.xy;
                let blur = (sample_linear(camera_tex, uv + vec2<f32>(px.x, 0.0))
                    + sample_linear(camera_tex, uv - vec2<f32>(px.x, 0.0))
                    + sample_linear(camera_tex, uv + vec2<f32>(0.0, px.y))
                    + sample_linear(camera_tex, uv - vec2<f32>(0.0, px.y))) * 0.25;
                cc = vec4<f32>(clamp(cc.rgb + (cc.rgb - blur.rgb) * sharpen * 1.5, vec3<f32>(0.0), vec3<f32>(1.0)), cc.a);
            }
            let lut_intensity = P.camera_b.z;
            if (lut_intensity > 0.0) {
                let n = P.camera_d.z;
                let coord = clamp(cc.rgb, vec3<f32>(0.0), vec3<f32>(1.0)) * ((n - 1.0) / n) + 0.5 / n;
                let graded = textureSampleLevel(lut_tex, lut_sampler, coord, 0.0);
                cc = vec4<f32>(mix(cc.rgb, graded.rgb, lut_intensity), cc.a);
            }
            if (cut > 0.0) {
                var m = sample_linear(matte_tex, uv).r;
                // Edge inset: erode the matte by that many output pixels.
                let inset = P.camera_e.w;
                if (inset > 0.0) {
                    let d = inset * P.camera_c.zw / r.zw;
                    let e = d * 0.7071;
                    m = min(m, min(
                        min(sample_linear(matte_tex, uv + vec2<f32>(d.x, 0.0)).r,
                            sample_linear(matte_tex, uv - vec2<f32>(d.x, 0.0)).r),
                        min(sample_linear(matte_tex, uv + vec2<f32>(0.0, d.y)).r,
                            sample_linear(matte_tex, uv - vec2<f32>(0.0, d.y)).r)));
                    m = min(m, min(
                        min(sample_linear(matte_tex, uv + e).r, sample_linear(matte_tex, uv - e).r),
                        min(sample_linear(matte_tex, uv + vec2<f32>(e.x, -e.y)).r,
                            sample_linear(matte_tex, uv + vec2<f32>(-e.x, e.y)).r)));
                }
                cover = cover * mix(1.0, matte_alpha(m), cut);
            }
            col = mix(col, vec4<f32>(to_linear(cc.rgb), 1.0), cover);
        }
    }

    // 4. Overlay.
    if (P.flags.w > 0.5) {
        col = over(linear_premul(sample_linear(overlay_tex, p / out_size)), col);
    }

    // 5. Output with dither noise.
    let noise = fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
    let rgb = clamp(to_srgb(col.rgb) + (noise - 0.5) / 255.0, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, 1.0);
}
