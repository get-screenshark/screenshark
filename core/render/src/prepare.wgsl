// Image preparation passes: plain copy, mip-level downsampling, and a separable
// Gaussian blur with edge clamping. Every pass draws one full-screen triangle.

@group(0) @binding(0) var src: texture_2d<f32>;

struct BlurParams {
    direction: vec2<i32>,
    radius: i32,
    sigma: f32,
}

@group(0) @binding(1) var<uniform> blur_params: BlurParams;
@group(0) @binding(2) var src_sampler: sampler;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index & 2u) * 2 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn last_texel() -> vec2<i32> {
    return vec2<i32>(textureDimensions(src)) - vec2<i32>(1, 1);
}

@fragment
fn fs_copy(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = min(vec2<i32>(floor(pos.xy)), last_texel());
    return textureLoad(src, p, 0);
}

// One mip level from the level above: a bilinear tap at the destination texel's normalized
// centre. For even sizes this is exactly the average of the 2×2 texels below; for odd sizes it
// keeps the image aligned in normalized coordinates.
@fragment
fn fs_downsample(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let src_size = vec2<f32>(textureDimensions(src));
    let dst_size = max(floor(src_size / 2.0), vec2<f32>(1.0));
    let uv = (floor(pos.xy) + 0.5) / dst_size;
    return textureSampleLevel(src, src_sampler, uv, 0.0);
}

