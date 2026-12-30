// Composited frames to YUV 4:2:0 for encoders, on the GPU (as OBS converts its output before
// encoding), so exports read back 1.5 bytes a pixel and convert nothing on the CPU. Luma per
// pixel; chroma per 2×2 block, filtered for left siting (H.264's default, and what exports are
// tagged): [1 2 1] / 4 across, centred on the left column, the two rows averaged.

@group(0) @binding(0) var src: texture_2d<f32>;

// Each output sample is dot(row.xyz, rgb) + row.w: the matrix, range and offsets folded in.
struct Conversion {
    y: vec4<f32>,
    cb: vec4<f32>,
    cr: vec4<f32>,
}

@group(0) @binding(1) var<uniform> conversion: Conversion;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index & 2u) * 2 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn sample(rgb: vec3<f32>, row: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(dot(row.xyz, rgb) + row.w, 0.0, 0.0, 1.0);
}

@fragment
fn fs_luma(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return sample(textureLoad(src, vec2<i32>(floor(pos.xy)), 0).rgb, conversion.y);
}

struct Chroma {
    @location(0) cb: vec4<f32>,
    @location(1) cr: vec4<f32>,
}

@fragment
fn fs_chroma(@builtin(position) pos: vec4<f32>) -> Chroma {
    let last = vec2<i32>(textureDimensions(src)) - vec2<i32>(1, 1);
    let c = vec2<i32>(floor(pos.xy)) * 2;
    let left = max(c.x - 1, 0);
    let centre = min(c.x, last.x);
    let right = min(c.x + 1, last.x);
    var sum = vec3<f32>(0.0);
    for (var dy = 0; dy < 2; dy = dy + 1) {
        let y = min(c.y + dy, last.y);
        sum = sum + textureLoad(src, vec2<i32>(left, y), 0).rgb
            + 2.0 * textureLoad(src, vec2<i32>(centre, y), 0).rgb
            + textureLoad(src, vec2<i32>(right, y), 0).rgb;
    }
    let rgb = sum / 8.0;
    return Chroma(sample(rgb, conversion.cb), sample(rgb, conversion.cr));
}
