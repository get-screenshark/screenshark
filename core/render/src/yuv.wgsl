// Decoded video (planar YUV 4:2:0) to RGB on the GPU, into the screen's first mip level, as
// players hand decoder output to the GPU instead of converting it on the CPU. One full-screen
// triangle; each output texel reads its luma texel and filters the half-size chroma planes.

@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var cb_plane: texture_2d<f32>;
@group(0) @binding(2) var cr_plane: texture_2d<f32>;
@group(0) @binding(3) var chroma_sampler: sampler;

// rgb = (r, g, b) · (Y, Cb, Cr, 1), with the matrix, range and offsets folded in; samples are
// first clamped to the range the video may use (`min`, `max`: Y, Cb, Cr), as players do.
struct Conversion {
    r: vec4<f32>,
    g: vec4<f32>,
    b: vec4<f32>,
    min: vec4<f32>,
    max: vec4<f32>,
}

@group(0) @binding(4) var<uniform> conversion: Conversion;

@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32(i32(index & 1u) * 4 - 1);
    let y = f32(i32(index & 2u) * 2 - 1);
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs_yuv(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(luma));
    let p = min(vec2<i32>(floor(pos.xy)), vec2<i32>(size) - vec2<i32>(1, 1));
    // H.264 and HEVC site chroma with the left luma sample of each pair (vertically between
    // rows): half a luma texel right of where a centred sample would be read.
    let uv = (floor(pos.xy) + vec2<f32>(1.0, 0.5)) / size;
    let raw = vec3<f32>(
        textureLoad(luma, p, 0).r,
        textureSampleLevel(cb_plane, chroma_sampler, uv, 0.0).r,
        textureSampleLevel(cr_plane, chroma_sampler, uv, 0.0).r,
    );
    let ycc = vec4<f32>(clamp(raw, conversion.min.xyz, conversion.max.xyz), 1.0);
    let rgb = vec3<f32>(dot(conversion.r, ycc), dot(conversion.g, ycc), dot(conversion.b, ycc));
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
