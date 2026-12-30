//! The composition background, drawn as the Mac app draws it: solid colours, linear gradients,
//! image files (cropped to fill), and procedural wallpapers — soft radial blobs over a base
//! colour, blurred into a mesh-gradient look, with an optional sheen, bokeh and film grain.
//!
//! Deterministic: the same inputs always give the same pixels.

use std::path::{Path, PathBuf};

use screenshark_core::Color;
use screenshark_core::package::style::Background;

use crate::Image;
use crate::canvas::{Blend, Canvas, Rgba, hex};

/// A soft disc of colour; position and radius in units of the image (radius of the long side).
struct Blob {
    x: f64,
    y: f64,
    r: f64,
    color: u32,
    alpha: f32,
}

const fn blob(x: f64, y: f64, r: f64, color: u32, alpha: f32) -> Blob {
    Blob {
        x,
        y,
        r,
        color,
        alpha,
    }
}

/// Out-of-focus highlights scattered with a seeded generator.
struct Bokeh {
    seed: u64,
    count: usize,
    colors: &'static [u32],
    min_radius: f64,
    max_radius: f64,
    opacity: f64,
}

/// A built-in wallpaper.
pub struct Wallpaper {
    pub name: &'static str,
    base: u32,
    blobs: &'static [Blob],
    /// Overlay grain strength 0…1; a faint amount is always applied to break up banding.
    grain: f64,
    bokeh: Option<Bokeh>,
    /// Gentle top-left light / bottom-right shade, 0…1.
    sheen: f64,
}

const SHEEN: f64 = 0.25;

/// The built-in wallpapers, in display order.
pub static WALLPAPERS: [Wallpaper; 16] = [
    Wallpaper {
        name: "Aurora",
        base: 0x0E1440,
        blobs: &[
            blob(0.12, 0.15, 0.45, 0x2F55E0, 0.9),
            blob(0.22, 0.8, 0.5, 0x14C8B0, 1.0),
            blob(0.46, 0.55, 0.34, 0x4ADE80, 0.9),
            blob(0.58, 0.18, 0.3, 0x22D3EE, 0.55),
            blob(0.82, 0.28, 0.5, 0x7C3AED, 1.0),
            blob(0.98, 0.9, 0.4, 0xDB2777, 0.7),
        ],
        grain: 0.1,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Sunset",
        base: 0xFF8A5B,
        blobs: &[
            blob(0.12, 0.15, 0.55, 0xFFC46B, 1.0),
            blob(0.82, 0.2, 0.5, 0xFF5E7E, 1.0),
            blob(0.92, 0.98, 0.55, 0x8A4FFF, 1.0),
            blob(0.28, 0.9, 0.45, 0xFF6B3D, 1.0),
            blob(0.5, 0.5, 0.28, 0xFFD9A0, 0.55),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Ocean",
        base: 0x0A2A5E,
        blobs: &[
            blob(0.25, 0.28, 0.55, 0x1F7AE0, 1.0),
            blob(0.78, 0.72, 0.5, 0x16C0DB, 1.0),
            blob(0.88, 0.12, 0.42, 0x0E4FA8, 1.0),
            blob(0.1, 0.92, 0.38, 0x5EEAD4, 0.65),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Mint",
        base: 0xCFF3E1,
        blobs: &[
            blob(0.18, 0.28, 0.5, 0x86E3BD, 1.0),
            blob(0.82, 0.18, 0.45, 0xB8F2DA, 1.0),
            blob(0.75, 0.88, 0.5, 0x5FD0C4, 1.0),
            blob(0.42, 0.68, 0.35, 0xEFFFF7, 0.8),
            blob(0.04, 0.96, 0.35, 0x9BE59A, 0.7),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Lavender",
        base: 0xE3DAFF,
        blobs: &[
            blob(0.18, 0.22, 0.5, 0xB3A0FF, 1.0),
            blob(0.86, 0.28, 0.48, 0xF4C3EE, 1.0),
            blob(0.7, 0.92, 0.5, 0x9384F0, 1.0),
            blob(0.35, 0.78, 0.36, 0xF3EEFF, 0.8),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Midnight",
        base: 0x05060F,
        blobs: &[
            blob(0.22, 0.25, 0.55, 0x1C2370, 1.0),
            blob(0.82, 0.78, 0.5, 0x3B1D72, 1.0),
            blob(0.88, 0.12, 0.38, 0x103E70, 0.75),
            blob(0.4, 0.98, 0.38, 0x2B2F8F, 0.5),
            blob(0.62, 0.45, 0.25, 0x4338CA, 0.45),
        ],
        grain: 0.35,
        bokeh: None,
        sheen: 0.15,
    },
    Wallpaper {
        name: "Ember",
        base: 0x220707,
        blobs: &[
            blob(0.3, 0.85, 0.55, 0xC2261B, 1.0),
            blob(0.12, 1.0, 0.38, 0xFF6A1A, 1.0),
            blob(0.8, 0.3, 0.5, 0x7A0F2E, 1.0),
            blob(0.02, 1.05, 0.22, 0xFFB03A, 0.75),
            blob(0.95, 0.95, 0.3, 0xE2452B, 0.5),
            blob(0.38, 0.62, 0.3, 0xFF7A2E, 0.6),
        ],
        grain: 0.3,
        bokeh: None,
        sheen: 0.1,
    },
    Wallpaper {
        name: "Sand",
        base: 0xE7D3B6,
        blobs: &[
            blob(0.25, 0.25, 0.5, 0xF7EAD6, 1.0),
            blob(0.82, 0.82, 0.5, 0xD2AD84, 1.0),
            blob(0.88, 0.18, 0.42, 0xF0C9AA, 1.0),
            blob(0.08, 0.95, 0.35, 0xC59D74, 0.6),
        ],
        grain: 0.4,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Graphite",
        base: 0x1C1F24,
        blobs: &[
            blob(0.2, 0.15, 0.55, 0x434955, 1.0),
            blob(0.82, 0.88, 0.55, 0x0E1013, 1.0),
            blob(0.78, 0.22, 0.32, 0x555D6C, 0.55),
        ],
        grain: 0.45,
        bokeh: None,
        sheen: 0.2,
    },
    Wallpaper {
        name: "Peach",
        base: 0xFFC7B0,
        blobs: &[
            blob(0.18, 0.82, 0.5, 0xFF9578, 1.0),
            blob(0.82, 0.18, 0.5, 0xFFE3B0, 1.0),
            blob(0.9, 0.88, 0.45, 0xFF93AE, 1.0),
            blob(0.38, 0.28, 0.35, 0xFFF3EA, 0.85),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Glacier",
        base: 0xD7E8FA,
        blobs: &[
            blob(0.15, 0.2, 0.5, 0xFFFFFF, 0.9),
            blob(0.82, 0.3, 0.48, 0x9EC5F2, 1.0),
            blob(0.6, 0.9, 0.5, 0x7FB0EA, 1.0),
            blob(0.1, 0.9, 0.35, 0xC5ECF5, 1.0),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Blossom",
        base: 0xFFD3E4,
        blobs: &[
            blob(0.2, 0.3, 0.5, 0xFF97C0, 1.0),
            blob(0.85, 0.2, 0.45, 0xFFC7A6, 1.0),
            blob(0.75, 0.85, 0.5, 0xE2A3FF, 1.0),
            blob(0.4, 0.75, 0.32, 0xFFF0F6, 0.8),
        ],
        grain: 0.0,
        bokeh: None,
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Nebula",
        base: 0x0D0420,
        blobs: &[
            blob(0.3, 0.4, 0.5, 0x6B1FB0, 1.0),
            blob(0.75, 0.65, 0.42, 0xE0428A, 0.85),
            blob(0.88, 0.15, 0.38, 0x1E3FC4, 1.0),
            blob(0.55, 0.5, 0.18, 0x2BC0E4, 0.6),
            blob(0.08, 0.95, 0.3, 0x3A0F6B, 1.0),
        ],
        grain: 0.55,
        bokeh: None,
        sheen: 0.1,
    },
    Wallpaper {
        name: "Lagoon Bokeh",
        base: 0x07394A,
        blobs: &[
            blob(0.2, 0.2, 0.55, 0x0F766E, 1.0),
            blob(0.85, 0.8, 0.55, 0x0B4F8A, 1.0),
            blob(0.6, 0.35, 0.4, 0x14B8A6, 0.7),
        ],
        grain: 0.0,
        bokeh: Some(Bokeh {
            seed: 11,
            count: 16,
            colors: &[0xFFFFFF, 0x99F6E4, 0x67E8F9],
            min_radius: 0.012,
            max_radius: 0.07,
            opacity: 0.26,
        }),
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Citrus Bokeh",
        base: 0xF59E0B,
        blobs: &[
            blob(0.15, 0.2, 0.55, 0xFDE68A, 1.0),
            blob(0.85, 0.85, 0.55, 0xEA580C, 1.0),
            blob(0.8, 0.15, 0.4, 0xFBBF24, 0.8),
            blob(0.2, 0.95, 0.4, 0xF97316, 0.7),
        ],
        grain: 0.0,
        bokeh: Some(Bokeh {
            seed: 23,
            count: 20,
            colors: &[0xFFFFFF, 0xFFF7D6, 0xFFE4A8],
            min_radius: 0.015,
            max_radius: 0.07,
            opacity: 0.32,
        }),
        sheen: SHEEN,
    },
    Wallpaper {
        name: "Twilight Bokeh",
        base: 0x150F33,
        blobs: &[
            blob(0.2, 0.25, 0.55, 0x3B2A8F, 1.0),
            blob(0.85, 0.8, 0.55, 0x7E2A7A, 1.0),
            blob(0.75, 0.2, 0.35, 0x1E3A8A, 0.8),
        ],
        grain: 0.2,
        bokeh: Some(Bokeh {
            seed: 37,
            count: 24,
            colors: &[0xFDA4AF, 0xFDE68A, 0xC4B5FD],
            min_radius: 0.012,
            max_radius: 0.065,
            opacity: 0.35,
        }),
        sheen: SHEEN,
    },
];

/// Soft, roughly Gaussian falloff of a blob: `(position, alpha factor)`.
const FALLOFF: [(f32, f32); 7] = [
    (0.0, 1.0),
    (0.15, 0.9),
    (0.3, 0.68),
    (0.45, 0.42),
    (0.6, 0.2),
    (0.78, 0.06),
    (1.0, 0.0),
];

/// SplitMix64, uniform in [0, 1).
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Where image backgrounds come from.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    /// Folder that relative image paths are resolved against (the project package).
    pub base_dir: Option<PathBuf>,
    /// The desktop picture, for [`Background::SystemWallpaper`].
    pub system_wallpaper: Option<PathBuf>,
    /// What an image background shows when its picture can't be read (Screen Studio shows the
    /// background's colour); the first wallpaper if `None`.
    pub fallback_color: Option<Color>,
}

fn rgba(c: Color) -> Rgba {
    [c.r as f32, c.g as f32, c.b as f32, c.a as f32]
}

/// What a rendered background depends on, to reuse it.
#[derive(PartialEq)]
struct Key {
    background: Background,
    width: u32,
    height: u32,
    blur: u64,
    base_dir: Option<PathBuf>,
    system_wallpaper: Option<PathBuf>,
    /// When the picture file changed, for image backgrounds.
    modified: Option<std::time::SystemTime>,
}

/// Backgrounds kept for reuse: drawing and blurring one takes a few hundred milliseconds, and
/// the editor sets the background up again for every edit, most of which don't change it
/// (each background is kept twice: sharp, and blurred for zooms).
const KEPT: usize = 6;
/// Larger images (exports at 4K, drawn once) aren't kept; the preview's, up to a Retina
/// display's size, are.
const KEPT_BYTES: usize = 24 << 20;

/// Renders `background` at `width × height`. `blur` 0…1 blurs it by up to 5% of the long side
/// (solid colours are never blurred). Recent results are reused.
pub fn render(
    background: &Background,
    width: u32,
    height: u32,
    blur: f64,
    sources: &Sources,
) -> Image {
    use std::sync::{Mutex, PoisonError};
    static KEEP: Mutex<Vec<(Key, Image)>> = Mutex::new(Vec::new());
    let blur = if blur.is_finite() {
        blur.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let picture = match background {
        Background::Image { path } => Some(resolve(Path::new(path), sources)),
        Background::SystemWallpaper => sources.system_wallpaper.clone(),
        _ => None,
    };
    let key = Key {
        background: background.clone(),
        width,
        height,
        blur: blur.to_bits(),
        base_dir: sources.base_dir.clone(),
        system_wallpaper: sources.system_wallpaper.clone(),
        modified: picture.and_then(|p| std::fs::metadata(p).ok()?.modified().ok()),
    };
    if let Some((_, image)) = KEEP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(k, _)| *k == key)
    {
        return image.clone();
    }
    let image = draw(background, width, height, blur, sources);
    if image.bytes.len() <= KEPT_BYTES {
        let mut kept = KEEP.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() == KEPT {
            kept.remove(0);
        }
        kept.push((key, image.clone()));
    }
    image
}

/// An image background's file: relative paths are inside the project package.
fn resolve(path: &Path, sources: &Sources) -> PathBuf {
    match &sources.base_dir {
        Some(base) if path.is_relative() => base.join(path),
        _ => path.to_path_buf(),
    }
}

fn draw(background: &Background, width: u32, height: u32, blur: f64, sources: &Sources) -> Image {
    let (w, h) = (width.max(1) as usize, height.max(1) as usize);
    // A picture that can't be read: the background's colour, else the first wallpaper.
    let fallback = || match sources.fallback_color {
        Some(c) => (Canvas::new(w, h, rgba(c)), None),
        None => (wallpaper(&WALLPAPERS[0], w, h), Some(WALLPAPERS[0].grain)),
    };
    let (mut content, grain) = match background {
        Background::Color(c) => return Canvas::new(w, h, rgba(*c)).to_image(),
        Background::Gradient { colors, .. } => (gradient(colors, w, h), None),
        Background::Wallpaper(name) => {
            let spec = WALLPAPERS
                .iter()
                .find(|s| s.name == name)
                .unwrap_or(&WALLPAPERS[0]);
            (wallpaper(spec, w, h), Some(spec.grain))
        }
        Background::SystemWallpaper => match sources
            .system_wallpaper
            .as_deref()
            .and_then(|p| aspect_fill(p, w, h))
        {
            Some(c) => (c, None),
            None => fallback(),
        },
        Background::Image { path } => {
            let path = resolve(Path::new(path), sources);
            match aspect_fill(&path, w, h) {
                Some(c) => (c, None),
                None => fallback(),
            }
        }
    };
    if blur > 0.0 {
        // 5% of the frame's width at full strength.
        content = blurred(&content, blur * 0.05 * w as f64);
    }
    let mut out = content.resized(w, h);
    if let Some(amount) = grain {
        apply_grain(&mut out, amount);
    }
    out.to_image()
}

/// Gaussian blur of `radius` pixels, done at reduced resolution for large radii (the result is
/// soft anyway): the returned canvas may be smaller than the input.
fn blurred(image: &Canvas, radius: f64) -> Canvas {
    if radius < 0.5 {
        return image.clone();
    }
    let k = (12.0 / radius).min(1.0);
    let mut out = if k < 1.0 {
        image.resized(
            (image.width as f64 * k).ceil() as usize,
            (image.height as f64 * k).ceil() as usize,
        )
    } else {
        image.clone()
    };
    out.blur(radius * k);
    out
}

/// A linear gradient from the top-left corner to the bottom-right one (the image's diagonal,
/// whatever its shape), colours evenly spaced.
pub fn gradient(colors: &[Color], w: usize, h: usize) -> Canvas {
    match colors {
        [] => return Canvas::new(w, h, [0.0, 0.0, 0.0, 1.0]),
        [c] => return Canvas::new(w, h, rgba(*c)),
        _ => {}
    }
    // In normalized coordinates the ramp runs (0, 0) → (1, 1): t = (x / w + y / h) / 2. As a
    // pixel-space ramp from the origin that is the end point k × (1/w, 1/h) with
    // k = 2 / (1/w² + 1/h²).
    let (iw, ih) = (1.0 / w as f64, 1.0 / h as f64);
    let k = 2.0 / (iw * iw + ih * ih);
    let start = (0.0, 0.0);
    let end = (k * iw, k * ih);
    let last = (colors.len() - 1) as f32;
    let stops: Vec<(f32, Rgba)> = colors
        .iter()
        .enumerate()
        .map(|(i, c)| (i as f32 / last, rgba(*c)))
        .collect();
    // Extended past both ends: fill with the end colours first, then draw the ramp over it.
    let mut canvas = Canvas::new(w, h, [0.0; 4]);
    let len2 = (end.0 - start.0).powi(2) + (end.1 - start.1).powi(2);
    for y in 0..h {
        for x in 0..w {
            let t = ((x as f64 + 0.5 - start.0) * (end.0 - start.0)
                + (y as f64 + 0.5 - start.1) * (end.1 - start.1))
                / len2.max(1e-12);
            let edge = if t < 0.0 {
                stops[0].1
            } else {
                stops[stops.len() - 1].1
            };
            if !(0.0..=1.0).contains(&t) {
                canvas.px[y * w + x] = [
                    edge[0] * edge[3],
                    edge[1] * edge[3],
                    edge[2] * edge[3],
                    edge[3],
                ];
            }
        }
    }
    canvas.linear_gradient(start, end, &stops, Blend::Normal);
    canvas
}

/// An image file cropped to fill `w × h`, keeping its aspect ratio.
fn aspect_fill(path: &Path, w: usize, h: usize) -> Option<Canvas> {
    let image = crate::load_image(path)?;
    let (iw, ih) = (image.width as f64, image.height as f64);
    let s = (w as f64 / iw).max(h as f64 / ih);
    let (dw, dh) = ((iw * s).round() as usize, (ih * s).round() as usize);
    let scaled = Canvas::from_image(&image).resized(dw.max(w), dh.max(h));
    let (ox, oy) = ((scaled.width - w) / 2, (scaled.height - h) / 2);
    let mut out = Canvas::new(w, h, [0.0; 4]);
    for y in 0..h {
        let row = (y + oy) * scaled.width + ox;
        out.px[y * w..(y + 1) * w].copy_from_slice(&scaled.px[row..row + w]);
    }
    Some(out)
}

/// The wallpaper's art at a small working size (it is entirely soft, so upscaling loses
/// nothing): 384 pixels on the long side at most.
fn wallpaper(spec: &Wallpaper, width: usize, height: usize) -> Canvas {
    let k = (384.0 / width.max(height) as f64).min(1.0);
    let w = ((width as f64 * k).round() as usize).max(1);
    let h = ((height as f64 * k).round() as usize).max(1);
    let (wf, hf) = (w as f64, h as f64);
    let long = wf.max(hf);

    let mut canvas = Canvas::new(w, h, hex(spec.base, 1.0));
    for b in spec.blobs {
        let c = hex(b.color, 1.0);
        let stops: Vec<(f32, Rgba)> = FALLOFF
            .iter()
            .map(|&(t, a)| (t, [c[0], c[1], c[2], b.alpha * a]))
            .collect();
        canvas.radial_gradient((b.x * wf, b.y * hf), b.r * long, &stops, Blend::Normal);
    }
    let mut mesh = blurred(&canvas, 0.06 * long);

    if spec.sheen > 0.0 || spec.bokeh.is_some() {
        let mut top = mesh.resized(w, h);
        if spec.sheen > 0.0 {
            let s = spec.sheen as f32;
            let stops = [
                (0.0, [1.0, 1.0, 1.0, 0.22 * s]),
                (0.45, [1.0, 1.0, 1.0, 0.0]),
                (0.55, [0.0, 0.0, 0.0, 0.0]),
                (1.0, [0.0, 0.0, 0.0, 0.3 * s]),
            ];
            top.linear_gradient((0.0, 0.0), (wf, hf), &stops, Blend::Normal);
        }
        if let Some(bokeh) = &spec.bokeh {
            draw_bokeh(bokeh, &mut top);
        }
        mesh = top;
    }
    mesh
}

fn draw_bokeh(bokeh: &Bokeh, canvas: &mut Canvas) {
    let mut rng = SplitMix(bokeh.seed);
    let (wf, hf) = (canvas.width as f64, canvas.height as f64);
    let long = wf.max(hf);
    for _ in 0..bokeh.count {
        // Drawn in Core Graphics' bottom-left space: flip y.
        let x = rng.next() * wf;
        let y = hf - rng.next() * hf;
        // Biased toward small discs with a few large ones.
        let t = rng.next().powf(2.2);
        let r = (bokeh.min_radius + (bokeh.max_radius - bokeh.min_radius) * t) * long;
        let a = (bokeh.opacity * (0.35 + 0.65 * rng.next()) * (1.0 - 0.4 * t)) as f32;
        let n = bokeh.colors.len();
        let c = hex(bokeh.colors[(rng.next() * n as f64) as usize % n], 1.0);
        let stops = [
            (0.0, [c[0], c[1], c[2], a * 0.75]),
            (0.78, [c[0], c[1], c[2], a]),
            (0.9, [c[0], c[1], c[2], a * 0.6]),
            (1.0, [c[0], c[1], c[2], 0.0]),
        ];
        canvas.radial_gradient((x, y), r, &stops, Blend::Screen);
    }
}

/// The tileable 128×128 grey noise, from a fixed seed.
fn noise_tile() -> Vec<f32> {
    let mut rng = SplitMix(0x5EED);
    (0..128 * 128)
        .map(|_| {
            // Sum of two uniforms: triangular around mid-grey.
            let v = ((rng.next() + rng.next()) * 127.5).clamp(0.0, 255.0) as u8;
            f32::from(v) / 255.0
        })
        .collect()
}

/// Overlay-blends the noise tile at `0.04 + 0.16 × amount` opacity, tiled from the bottom-left
/// corner as Core Graphics tiles it.
fn apply_grain(canvas: &mut Canvas, amount: f64) {
    let tile = noise_tile();
    let alpha = (0.04 + 0.16 * amount) as f32;
    let (w, h) = (canvas.width, canvas.height);
    for y in 0..h {
        let row = 127 - (h - 1 - y) % 128;
        for x in 0..w {
            let n = tile[row * 128 + x % 128];
            for v in canvas.px[y * w + x].iter_mut().take(3) {
                let b = *v;
                let overlay = if b <= 0.5 {
                    2.0 * b * n
                } else {
                    1.0 - 2.0 * (1.0 - b) * (1.0 - n)
                };
                *v = b + (overlay - b) * alpha;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(image: &Image, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * image.width + x) * 4) as usize;
        image.bytes[o..o + 4].try_into().unwrap()
    }

    #[test]
    fn every_wallpaper_renders_opaque_and_deterministic() {
        for spec in &WALLPAPERS {
            let bg = Background::Wallpaper(spec.name.into());
            let a = render(&bg, 320, 180, 0.0, &Sources::default());
            assert_eq!((a.width, a.height), (320, 180));
            assert!(a.bytes.chunks(4).all(|p| p[3] == 255), "{}", spec.name);
            assert_eq!(
                a,
                render(&bg, 320, 180, 0.0, &Sources::default()),
                "{}",
                spec.name
            );
        }
    }

    #[test]
    fn aurora_looks_like_aurora() {
        let a = render(
            &Background::Wallpaper("Aurora".into()),
            384,
            216,
            0.0,
            &Sources::default(),
        );
        // Blue top-left (blob 0x2F55E0), teal bottom-left (0x14C8B0), violet right (0x7C3AED).
        let [b, g, r, _] = px(&a, 40, 30);
        assert!(b > r && b > 100, "top-left {r},{g},{b}");
        let [b, g, r, _] = px(&a, 70, 180);
        assert!(g > r && g > 100, "bottom-left {r},{g},{b}");
        let [b, _, r, _] = px(&a, 320, 60);
        assert!(r > 60 && b > 120, "right {r},{b}");
    }

    #[test]
    fn unknown_wallpapers_and_missing_images_fall_back_to_the_first() {
        let aurora = render(
            &Background::Wallpaper("Aurora".into()),
            64,
            36,
            0.0,
            &Sources::default(),
        );
        let unknown = render(
            &Background::Wallpaper("Nope".into()),
            64,
            36,
            0.0,
            &Sources::default(),
        );
        let missing = render(
            &Background::Image {
                path: "/no/such.png".into(),
            },
            64,
            36,
            0.0,
            &Sources::default(),
        );
        assert_eq!(unknown, aurora);
        assert_eq!(missing, aurora);
    }

    #[test]
    fn blur_softens() {
        let colors = [
            Color::new(0.0, 0.0, 0.0, 1.0),
            Color::new(1.0, 1.0, 1.0, 1.0),
        ];
        let bg = Background::Gradient {
            colors: colors.to_vec(),
            angle: 0.0,
        };
        let sharp = render(&bg, 400, 10, 0.0, &Sources::default());
        let soft = render(&bg, 400, 10, 1.0, &Sources::default());
        // The darkest and lightest corners pulled toward the middle grey.
        assert!(px(&soft, 0, 0)[0] > px(&sharp, 0, 0)[0]);
        assert!(px(&soft, 399, 9)[0] < px(&sharp, 399, 9)[0]);
        // Solid colours are never blurred.
        let solid = render(
            &Background::Color(Color::WHITE),
            8,
            8,
            1.0,
            &Sources::default(),
        );
        assert!(solid.bytes.iter().all(|&b| b == 255));
    }

    #[test]
    fn gradients_run_top_left_to_bottom_right() {
        let bg = Background::Gradient {
            colors: vec![Color::new(0.0, 0.0, 0.0, 1.0), Color::WHITE],
            angle: 0.0,
        };
        let img = render(&bg, 160, 90, 0.0, &Sources::default());
        assert!(px(&img, 0, 0)[0] < 20);
        assert!(px(&img, 159, 89)[0] > 235);
        // Top-right and bottom-left sit halfway along the normalized diagonal.
        let (tr, bl) = (px(&img, 159, 0)[0], px(&img, 0, 89)[0]);
        assert!((i32::from(tr) - i32::from(bl)).abs() < 12, "{tr} vs {bl}");
    }

    #[test]
    fn noise_is_centred_on_mid_grey() {
        let tile = noise_tile();
        let mean = tile.iter().sum::<f32>() / tile.len() as f32;
        assert!((mean - 0.5).abs() < 0.01, "mean {mean}");
    }
}
