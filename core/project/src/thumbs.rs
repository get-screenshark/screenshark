//! Small pictures from frames: project thumbnails, wallpaper swatches, sharing's thumbnail.

use screenshark_raster::Image;

/// A BGRA image as RGBA, at most `max_width` pixels wide (its width, height and bytes): each
/// pixel the average of four spread across the ones it stands for (quick enough for a strip
/// of frames).
pub fn rgba(image: &Image, max_width: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = (image.width.max(1), image.height.max(1));
    let f = (w.div_ceil(max_width.max(1))).max(1);
    let (ow, oh) = ((w / f).max(1), (h / f).max(1));
    let bytes = &image.bytes;
    // Where in each block the four samples sit.
    let (near, far) = (f / 4, (3 * f) / 4);
    let mut out = vec![0u8; (ow * oh * 4) as usize];
    for y in 0..oh {
        let rows = [(y * f + near).min(h - 1), (y * f + far).min(h - 1)];
        for x in 0..ow {
            let cols = [(x * f + near).min(w - 1), (x * f + far).min(w - 1)];
            let mut sum = [0u32; 4];
            for row in rows {
                for col in cols {
                    let i = ((row * w + col) * 4) as usize;
                    if let Some(px) = bytes.get(i..i + 4) {
                        for (total, v) in sum.iter_mut().zip(px) {
                            *total += u32::from(*v);
                        }
                    }
                }
            }
            let o = ((y * ow + x) * 4) as usize;
            // BGRA → RGBA.
            out[o] = (sum[2] / 4) as u8;
            out[o + 1] = (sum[1] / 4) as u8;
            out[o + 2] = (sum[0] / 4) as u8;
            out[o + 3] = (sum[3] / 4) as u8;
        }
    }
    (ow, oh, out)
}
