//! YUV ↔ RGB matrices and ranges for swscale, which `ffmpeg-next` does not wrap.

use std::ffi::c_int;

use ff::ffi;
use ff::software::scaling;
use ff::util::color;
use ffmpeg_next as ff;

/// swscale's coefficient set for a colour space.
fn coefficients(space: color::Space) -> *const c_int {
    let id = match space {
        color::Space::BT709 => ffi::SWS_CS_ITU709,
        color::Space::FCC => ffi::SWS_CS_FCC,
        color::Space::SMPTE240M => ffi::SWS_CS_SMPTE240M,
        color::Space::BT2020NCL | color::Space::BT2020CL => ffi::SWS_CS_BT2020,
        _ => ffi::SWS_CS_ITU601,
    };
    // SAFETY: returns a pointer to a static table for any id.
    unsafe { ffi::sws_getCoefficients(id) }
}

/// Unit brightness, contrast and saturation in swscale's 16.16 fixed point.
const ONE: c_int = 1 << 16;

/// Makes `ctx` (YUV in, RGB out) read the input with `space`'s matrix, in full (`full_range`)
/// or video range, and write full-range RGB.
pub fn set_yuv_to_rgb(ctx: &mut scaling::Context, space: color::Space, full_range: bool) {
    let table = coefficients(space);
    // SAFETY: `ctx` is a live scaling context and both tables are static.
    unsafe {
        ffi::sws_setColorspaceDetails(
            ctx.as_mut_ptr(),
            table,
            c_int::from(full_range),
            table,
            1,
            0,
            ONE,
            ONE,
        );
    }
}

/// Makes `ctx` (RGB in, YUV out) write video-range YUV with `space`'s matrix.
pub fn set_rgb_to_yuv(ctx: &mut scaling::Context, space: color::Space) {
    let table = coefficients(space);
    // SAFETY: `ctx` is a live scaling context and both tables are static.
    unsafe {
        ffi::sws_setColorspaceDetails(ctx.as_mut_ptr(), table, 1, table, 0, 0, ONE, ONE);
    }
}
