//! A small floating-point RGBA canvas with the few Core Graphics operations the Mac app's
//! drawing uses: fills, linear and radial gradients, normal and screen blending, resizing and
//! Gaussian blur.
//!
//! Pixels are premultiplied RGBA in 0…1, in sRGB without linearization (as Core Graphics blends
//! in an sRGB context). Shapes are sampled at pixel centres; coordinates have a top-left origin.

use crate::Image;

/// A colour: straight (not premultiplied) RGBA in 0…1.
pub type Rgba = [f32; 4];

/// `0xRRGGBB` with alpha `a`.
pub fn hex(rgb: u32, a: f32) -> Rgba {
    let c = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
    [c(16), c(8), c(0), a]
}

/// How a drawn colour combines with what is below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    /// Source over.
    Normal,
    /// `1 − (1 − backdrop)(1 − source)`.
    Screen,
}

/// Gradient stops: positions 0…1, ascending, with straight colours.
pub type Stops<'a> = &'a [(f32, Rgba)];

/// The colour at `t` of `stops`, interpolated between neighbours (straight components).
fn sample(stops: Stops, t: f32) -> Rgba {
    let first = stops[0];
    if t <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let ((t0, c0), (t1, c1)) = (pair[0], pair[1]);
        if t <= t1 {
            let u = if t1 > t0 { (t - t0) / (t1 - t0) } else { 1.0 };
            return std::array::from_fn(|i| c0[i] + (c1[i] - c0[i]) * u);
        }
    }
    stops[stops.len() - 1].1
}

/// A premultiplied RGBA image of `f32`.
#[derive(Debug, Clone, PartialEq)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    /// Premultiplied RGBA, rows top to bottom.
    pub px: Vec<[f32; 4]>,
}

fn premultiply(c: Rgba) -> [f32; 4] {
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

impl Canvas {
    /// A canvas filled with `color`.
    pub fn new(width: usize, height: usize, color: Rgba) -> Self {
        Self {
            width,
            height,
            px: vec![premultiply(color); width * height],
        }
    }

    /// Composites premultiplied `src` onto pixel `i`.
    fn put(&mut self, i: usize, src: [f32; 4], blend: Blend) {
        let dst = &mut self.px[i];
        let a = src[3];
        match blend {
            Blend::Normal => {
                for c in 0..4 {
                    dst[c] = src[c] + dst[c] * (1.0 - a);
                }
            }
            Blend::Screen => {
                // Separable blend: B(cb, cs) = cb + cs − cb·cs, with alpha compositing.
                let da = dst[3];
                for c in 0..3 {
                    let (s, d) = (src[c], dst[c]);
                    dst[c] = s + d - s * d;
                }
                dst[3] = a + da - a * da;
            }
        }
    }

    /// A radial gradient from `center` (t = 0) out to `radius` (t = 1), drawn only inside the
    /// radius (Core Graphics without extend options).
    pub fn radial_gradient(&mut self, center: (f64, f64), radius: f64, stops: Stops, blend: Blend) {
        if radius <= 0.0 {
            return;
        }
        let (cx, cy) = center;
        let x0 = ((cx - radius).floor().max(0.0)) as usize;
        let x1 = ((cx + radius).ceil().max(0.0) as usize).min(self.width);
        let y0 = ((cy - radius).floor().max(0.0)) as usize;
        let y1 = ((cy + radius).ceil().max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            let dy = y as f64 + 0.5 - cy;
            for x in x0..x1 {
                let dx = x as f64 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt();
                if d > radius {
                    continue;
                }
                let c = sample(stops, (d / radius) as f32);
                self.put(y * self.width + x, premultiply(c), blend);
            }
        }
    }

    /// A linear gradient from `start` (t = 0) to `end` (t = 1), drawn only where `0 ≤ t ≤ 1`.
    pub fn linear_gradient(
        &mut self,
        start: (f64, f64),
        end: (f64, f64),
        stops: Stops,
        blend: Blend,
    ) {
        let (dx, dy) = (end.0 - start.0, end.1 - start.1);
        let len2 = dx * dx + dy * dy;
        if len2 <= 0.0 {
            return;
        }
        for y in 0..self.height {
            for x in 0..self.width {
                let t = ((x as f64 + 0.5 - start.0) * dx + (y as f64 + 0.5 - start.1) * dy) / len2;
                if !(0.0..=1.0).contains(&t) {
                    continue;
                }
                let c = sample(stops, t as f32);
                self.put(y * self.width + x, premultiply(c), blend);
            }
        }
    }

    /// The canvas scaled to `width × height`: area averaging when shrinking, bilinear
    /// interpolation (edges clamped) when growing.
    pub fn resized(&self, width: usize, height: usize) -> Canvas {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == (self.width, self.height) {
            return self.clone();
        }
        let mut out = Canvas::new(width, height, [0.0; 4]);
        let sx = self.width as f64 / width as f64;
        let sy = self.height as f64 / height as f64;
        for y in 0..height {
            for x in 0..width {
                out.px[y * width + x] = if sx > 1.0 || sy > 1.0 {
                    self.area(x as f64 * sx, y as f64 * sy, sx.max(1.0), sy.max(1.0))
                } else {
                    self.bilinear((x as f64 + 0.5) * sx - 0.5, (y as f64 + 0.5) * sy - 0.5)
                };
            }
        }
        out
    }

    /// The pixel at integer coordinates, clamped to the edges.
    fn at(&self, x: isize, y: isize) -> [f32; 4] {
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        self.px[y * self.width + x]
    }

    /// Bilinear sample at continuous pixel coordinates (pixel centres at integers).
    pub fn bilinear(&self, x: f64, y: f64) -> [f32; 4] {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
        let (x0, y0) = (x0 as isize, y0 as isize);
        let (a, b) = (self.at(x0, y0), self.at(x0 + 1, y0));
        let (c, d) = (self.at(x0, y0 + 1), self.at(x0 + 1, y0 + 1));
        std::array::from_fn(|i| {
            let top = a[i] + (b[i] - a[i]) * fx;
            let bottom = c[i] + (d[i] - c[i]) * fx;
            top + (bottom - top) * fy
        })
    }

    /// The average over the box `[x, x + w) × [y, y + h)`, weighting partly covered pixels.
    fn area(&self, x: f64, y: f64, w: f64, h: f64) -> [f32; 4] {
        let mut sum = [0.0f64; 4];
        let mut weight = 0.0;
        let (ys, ye) = (
            y.floor() as usize,
            ((y + h).ceil() as usize).min(self.height),
        );
        let (xs, xe) = (
            x.floor() as usize,
            ((x + w).ceil() as usize).min(self.width),
        );
        for py in ys..ye {
            let wy = ((py + 1) as f64).min(y + h) - (py as f64).max(y);
            for qx in xs..xe {
                let wx = ((qx + 1) as f64).min(x + w) - (qx as f64).max(x);
                let k = wx * wy;
                let p = self.px[py * self.width + qx];
                for i in 0..4 {
                    sum[i] += f64::from(p[i]) * k;
                }
                weight += k;
            }
        }
        std::array::from_fn(|i| (sum[i] / weight.max(1e-12)) as f32)
    }

    /// Gaussian blur with standard deviation `sigma` pixels, edges clamped.
    pub fn blur(&mut self, sigma: f64) {
        if sigma <= 0.0 {
            return;
        }
        let radius = (sigma * 3.0).ceil() as isize;
        let kernel: Vec<f32> = (-radius..=radius)
            .map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp() as f32)
            .collect();
        let total: f32 = kernel.iter().sum();
        let kernel: Vec<f32> = kernel.iter().map(|k| k / total).collect();
        let (w, h) = (self.width as isize, self.height as isize);
        let mut tmp = vec![[0.0f32; 4]; self.px.len()];
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for (k, wgt) in kernel.iter().enumerate() {
                    let p = self.at(x + k as isize - radius, y);
                    for i in 0..4 {
                        acc[i] += p[i] * wgt;
                    }
                }
                tmp[(y * w + x) as usize] = acc;
            }
        }
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.0f32; 4];
                for (k, wgt) in kernel.iter().enumerate() {
                    let yy = (y + k as isize - radius).clamp(0, h - 1);
                    let p = tmp[(yy * w + x) as usize];
                    for i in 0..4 {
                        acc[i] += p[i] * wgt;
                    }
                }
                self.px[(y * w + x) as usize] = acc;
            }
        }
    }

    /// Composites `top` (same size) over this canvas.
    pub fn draw_over(&mut self, top: &Canvas) {
        debug_assert_eq!((self.width, self.height), (top.width, top.height));
        for i in 0..self.px.len().min(top.px.len()) {
            self.put(i, top.px[i], Blend::Normal);
        }
    }

    /// Straight-alpha BGRA bytes.
    pub fn to_image(&self) -> Image {
        let mut bytes = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            let a = p[3].clamp(0.0, 1.0);
            let un = |v: f32| {
                if a > 0.0 {
                    (v / a).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let b = |v: f32| (v * 255.0).round() as u8;
            bytes.extend_from_slice(&[b(un(p[2])), b(un(p[1])), b(un(p[0])), b(a)]);
        }
        Image {
            width: self.width as u32,
            height: self.height as u32,
            bytes,
        }
    }

    /// Premultiplied BGRA bytes.
    pub fn to_premultiplied_image(&self) -> Image {
        let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut bytes = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            let a = b(p[3]);
            bytes.extend_from_slice(&[b(p[2]).min(a), b(p[1]).min(a), b(p[0]).min(a), a]);
        }
        Image {
            width: self.width as u32,
            height: self.height as u32,
            bytes,
        }
    }

    /// A canvas from straight-alpha BGRA.
    pub fn from_image(image: &Image) -> Canvas {
        let px = image
            .bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[b, g, r, a]| {
                premultiply([
                    f32::from(r) / 255.0,
                    f32::from(g) / 255.0,
                    f32::from(b) / 255.0,
                    f32::from(a) / 255.0,
                ])
            })
            .collect();
        Canvas {
            width: image.width as usize,
            height: image.height as usize,
            px,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradients_and_blending() {
        let mut c = Canvas::new(10, 10, [0.0, 0.0, 0.0, 1.0]);
        let white = [(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 0.0])];
        c.radial_gradient((5.0, 5.0), 4.0, &white, Blend::Normal);
        // Brightest at the centre, untouched outside the radius.
        assert!(c.px[5 * 10 + 5][0] > 0.8);
        assert_eq!(c.px[0], [0.0, 0.0, 0.0, 1.0]);
        // Screen never darkens.
        let before = c.px[5 * 10 + 5][0];
        let dark = [(0.0, [0.2, 0.2, 0.2, 1.0]), (1.0, [0.2, 0.2, 0.2, 1.0])];
        c.radial_gradient((5.0, 5.0), 2.0, &dark, Blend::Screen);
        assert!(c.px[5 * 10 + 5][0] >= before);
    }

    #[test]
    fn blur_keeps_flat_areas_and_spreads_edges() {
        let mut c = Canvas::new(20, 1, [0.0, 0.0, 0.0, 1.0]);
        for x in 10..20 {
            c.px[x] = [1.0, 1.0, 1.0, 1.0];
        }
        c.blur(2.0);
        assert!(c.px[0][0] < 1e-4 && c.px[19][0] > 0.999);
        assert!((c.px[9][0] + c.px[10][0] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn resizing_keeps_averages() {
        let mut c = Canvas::new(4, 4, [0.0, 0.0, 0.0, 1.0]);
        c.px[0] = [1.0, 1.0, 1.0, 1.0];
        let small = c.resized(2, 2);
        assert!((small.px[0][0] - 0.25).abs() < 1e-6);
        let big = small.resized(8, 8);
        assert_eq!((big.width, big.height), (8, 8));
    }

    #[test]
    fn image_round_trip() {
        let c = Canvas::new(2, 1, hex(0x336699, 1.0));
        let image = c.to_image();
        assert_eq!(&image.bytes[..4], &[0x99, 0x66, 0x33, 255]);
        assert_eq!(Canvas::from_image(&image).to_image(), image);
    }
}
