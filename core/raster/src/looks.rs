//! Colour grading for the camera: the built-in looks and user `.cube` files, as 3D lookup
//! tables of RGBA8 entries (red varying fastest). The recipes match the Mac app's exactly.

use std::path::Path;

use screenshark_core::package::style::{CameraLook, CameraStyle};

/// Lattice size of the built-in looks.
pub const SIZE: u32 = 33;

type Rgb = (f64, f64, f64);

fn luma(c: Rgb) -> f64 {
    0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2
}

/// Contrast S-curve around mid-grey; `k > 0` adds contrast.
fn curve(v: f64, k: f64) -> f64 {
    let x = v - 0.5;
    0.5 + x * (1.0 + k) - 4.0 * k * x * x * x
}

fn curve3(c: Rgb, k: (f64, f64, f64)) -> Rgb {
    (curve(c.0, k.0), curve(c.1, k.1), curve(c.2, k.2))
}

fn saturate(c: Rgb, s: f64) -> Rgb {
    let l = luma(c);
    (l + (c.0 - l) * s, l + (c.1 - l) * s, l + (c.2 - l) * s)
}

/// Tints shadows toward `shadow` and highlights toward `highlight` (RGB offsets).
fn split_tone(c: Rgb, shadow: Rgb, highlight: Rgb) -> Rgb {
    let l = luma(c);
    let (sw, hw) = ((1.0 - l) * (1.0 - l), l * l);
    (
        c.0 + shadow.0 * sw + highlight.0 * hw,
        c.1 + shadow.1 * sw + highlight.1 * hw,
        c.2 + shadow.2 * sw + highlight.2 * hw,
    )
}

fn lift(c: Rgb, black: f64, white: f64) -> Rgb {
    let k = white - black;
    (black + c.0 * k, black + c.1 * k, black + c.2 * k)
}

/// The graded colour of `c` under `look`.
pub fn grade(look: CameraLook, c: Rgb) -> Rgb {
    let even = |k| (k, k, k);
    match look {
        CameraLook::None => c,
        CameraLook::Studio => {
            let c = (
                curve(c.0, 0.12) * 1.02,
                curve(c.1, 0.12),
                curve(c.2, 0.12) * 0.98,
            );
            saturate(c, 1.06)
        }
        CameraLook::Cinema => {
            let c = split_tone(c, (-0.03, 0.02, 0.06), (0.06, 0.02, -0.04));
            saturate(curve3(c, even(0.2)), 0.92)
        }
        CameraLook::Film => {
            let c = lift(c, 0.05, 0.96);
            let c = curve3(c, (0.08, 0.06, 0.04));
            saturate(split_tone(c, (0.0, 0.02, 0.03), (0.03, 0.01, -0.02)), 0.88)
        }
        CameraLook::Golden => {
            let c = split_tone(c, (0.04, 0.01, -0.03), (0.08, 0.04, -0.06));
            saturate(curve3(c, even(0.08)), 1.08)
        }
        CameraLook::Cream => {
            let c = lift(c, 0.04, 0.98);
            saturate(split_tone(c, (0.03, 0.02, 0.0), (0.04, 0.03, 0.0)), 0.85)
        }
        CameraLook::Terra => {
            let c = split_tone(c, (0.03, 0.01, -0.02), (0.05, 0.02, -0.03));
            saturate(curve3(c, (0.1, 0.08, 0.06)), 0.75)
        }
        CameraLook::Moody => {
            let c = (
                curve(c.0 * 0.92, 0.25),
                curve(c.1 * 0.92, 0.25),
                curve(c.2 * 0.95, 0.25),
            );
            saturate(split_tone(c, (-0.02, 0.0, 0.04), (0.02, 0.0, -0.02)), 0.7)
        }
        CameraLook::Arctic => {
            let c = split_tone(c, (-0.03, 0.01, 0.06), (-0.02, 0.02, 0.05));
            saturate(curve3(c, even(0.1)), 0.9)
        }
        CameraLook::Neon => {
            let c = split_tone(c, (0.05, -0.02, 0.08), (-0.02, 0.04, 0.06));
            saturate(curve3(c, even(0.18)), 1.35)
        }
        CameraLook::Punch => saturate(curve3(c, even(0.3)), 1.25),
        CameraLook::Fade => saturate(lift(c, 0.1, 0.94), 0.7),
        CameraLook::Mono => {
            let l = curve(luma(c), 0.15);
            (l, l, l)
        }
    }
}

fn byte(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// The `SIZE³` lattice of a built-in look, or `None` for no look.
pub fn lattice(look: CameraLook) -> Option<Vec<u8>> {
    if look == CameraLook::None {
        return None;
    }
    let n = SIZE as usize;
    let step = (n - 1) as f64;
    let mut out = vec![255u8; n * n * n * 4];
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let c = grade(look, (r as f64 / step, g as f64 / step, b as f64 / step));
                let i = ((b * n + g) * n + r) * 4;
                out[i] = byte(c.0);
                out[i + 1] = byte(c.1);
                out[i + 2] = byte(c.2);
            }
        }
    }
    Some(out)
}

/// A `.cube` file's lattice: `(size, RGBA8 entries)`.
pub fn parse_cube(text: &str) -> Option<(u32, Vec<u8>)> {
    let mut size = 0usize;
    let mut values = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with("LUT_3D_SIZE") {
            size = t.split_whitespace().last()?.parse().ok()?;
            continue;
        }
        if t.chars().next().is_some_and(char::is_alphabetic) {
            continue;
        }
        let parts: Vec<f64> = t
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect();
        if parts.len() == 3 {
            values.extend(parts);
        }
    }
    let count = size.checked_pow(3)?;
    if size < 2 || values.len() != count * 3 {
        return None;
    }
    let mut data = vec![255u8; count * 4];
    for i in 0..count {
        for k in 0..3 {
            data[i * 4 + k] = byte(values[i * 3 + k]);
        }
    }
    Some((size as u32, data))
}

/// The LUT for a camera style — its `.cube` file if set and readable (relative paths from
/// `package`), else its built-in look — or `None` when no grading applies.
pub fn lut(style: &CameraStyle, package: Option<&Path>) -> Option<(u32, Vec<u8>)> {
    if let Some(path) = &style.custom_lut {
        let path = Path::new(path);
        let path = match package {
            Some(base) if path.is_relative() => base.join(path),
            _ => path.to_path_buf(),
        };
        if let Some(cube) = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| parse_cube(&t))
        {
            return Some(cube);
        }
    }
    lattice(style.look).map(|data| (SIZE, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_fixes_ends_and_mid_grey() {
        for k in [0.1, 0.3] {
            assert!((curve(0.5, k) - 0.5).abs() < 1e-12);
            assert!((curve(0.0, k) - 0.0).abs() < 1e-12);
            assert!((curve(1.0, k) - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn looks_change_colour_as_described() {
        let skin = (0.8, 0.6, 0.5);
        let mono = grade(CameraLook::Mono, skin);
        assert!(mono.0 == mono.1 && mono.1 == mono.2);
        // Punch saturates, Fade desaturates and lifts the blacks.
        let spread = |c: Rgb| c.0.max(c.1).max(c.2) - c.0.min(c.1).min(c.2);
        assert!(spread(grade(CameraLook::Punch, skin)) > spread(skin));
        assert!(spread(grade(CameraLook::Fade, skin)) < spread(skin));
        assert!(grade(CameraLook::Fade, (0.0, 0.0, 0.0)).0 > 0.05);
        // Golden warms the highlights.
        let g = grade(CameraLook::Golden, (0.9, 0.9, 0.9));
        assert!(g.0 > g.2);
    }

    #[test]
    fn lattices() {
        assert!(lattice(CameraLook::None).is_none());
        let n = SIZE as usize;
        let l = lattice(CameraLook::Mono).unwrap();
        assert_eq!(l.len(), n * n * n * 4);
        // Corners: black stays black, white stays white.
        assert_eq!(&l[..4], &[0, 0, 0, 255]);
        assert_eq!(&l[l.len() - 4..], &[255, 255, 255, 255]);
        // Red fastest: entry 1 is the first red step.
        let studio = lattice(CameraLook::Studio).unwrap();
        assert!(studio[4] > 0 && studio[5] == studio[1]);
    }

    #[test]
    fn cube_files() {
        let text = "# identity\nTITLE \"x\"\nLUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let (size, data) = parse_cube(text).unwrap();
        assert_eq!(size, 2);
        assert_eq!(&data[4..8], &[255, 0, 0, 255]);
        assert!(parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_none());
    }
}
