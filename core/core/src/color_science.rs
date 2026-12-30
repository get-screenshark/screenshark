//! OKLCH colour helpers for gradient backgrounds: the hue slider, the randomizer and the
//! gradient presets offered in the editor.

use std::ops::RangeInclusive;

use crate::model::Color;

/// A colour in OKLCH.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lch {
    pub l: f64,
    pub c: f64,
    /// Degrees.
    pub h: f64,
}

fn linear(v: f64) -> f64 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn gamma(v: f64) -> f64 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

pub fn lch(c: Color) -> Lch {
    let (r, g, b) = (linear(c.r), linear(c.g), linear(c.b));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    let ll = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
    let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
    let bb = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
    let mut h = bb.atan2(a).to_degrees();
    if h < 0.0 {
        h += 360.0;
    }
    Lch { l: ll, c: a.hypot(bb), h }
}

/// Linear sRGB for an OKLCH colour (may be out of gamut).
fn linear_rgb(p: Lch) -> (f64, f64, f64) {
    let hr = p.h.to_radians();
    let (a, b) = (p.c * hr.cos(), p.c * hr.sin());
    let l = (p.l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (p.l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (p.l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    (
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    )
}

pub fn rgb(p: Lch, alpha: f64) -> Color {
    let (r, g, b) = linear_rgb(p);
    let clamp = |v: f64| gamma(v.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    Color::new(clamp(r), clamp(g), clamp(b), alpha)
}

/// Largest chroma at this lightness and hue that stays inside sRGB.
pub fn max_chroma(lightness: f64, hue: f64) -> f64 {
    let (mut lo, mut hi) = (0.0, 0.4);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        let (r, g, b) = linear_rgb(Lch { l: lightness, c: mid, h: hue });
        if [r, g, b].iter().all(|v| (-1e-5..=1.0 + 1e-5).contains(v)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Hue (degrees) of the first stop, shown by the hue slider.
pub fn hue(colors: &[Color]) -> f64 {
    colors.first().map_or(0.0, |c| lch(*c).h)
}

/// Rotates every stop so the first stop lands on `hue`, keeping relative hues and each stop's
/// chroma relative to the most its lightness and hue allow.
pub fn rotate(colors: &[Color], to_hue: f64) -> Vec<Color> {
    let delta = to_hue - hue(colors);
    colors
        .iter()
        .map(|c| {
            let mut p = lch(*c);
            let max_before = max_chroma(p.l, p.h);
            let relative = if max_before > 1e-9 { (p.c / max_before).min(1.0) } else { 0.0 };
            p.h = (p.h + delta).rem_euclid(360.0);
            p.c = relative * max_chroma(p.l, p.h);
            rgb(p, c.a)
        })
        .collect()
}

fn hex(v: u32) -> Color {
    let ch = |s: u32| f64::from((v >> s) & 0xFF) / 255.0;
    Color::new(ch(16), ch(8), ch(0), 1.0)
}

/// Colours of a new gradient background.
pub fn default_gradient() -> Vec<Color> {
    vec![hex(0x4776E6), hex(0x8E54E9)]
}

/// The gradient presets offered in the editor (all at 45°).
pub fn gradient_presets() -> Vec<Vec<Color>> {
    const PRESETS: [&[u32]; 30] = [
        &[0xF5F7FA, 0xC3CFE2],
        &[0xA1C4FD, 0xC2E9FB],
        &[0xFFECD2, 0xFCB69F],
        &[0xE0C3FC, 0x8EC5FC],
        &[0xA8EDEA, 0xFED6E3],
        &[0xD4FC79, 0x96E6A1],
        &[0xFA709A, 0xFEE140],
        &[0xF6D365, 0xFDA085],
        &[0xEE0979, 0xFF6A00],
        &[0xF83600, 0xF9D423],
        &[0x3A1C71, 0xD76D77, 0xFFAF7B],
        &[0xFCC5E4, 0xFDA34B, 0xFF7882, 0xC8699E, 0x7046AA, 0x0C1DB8, 0x020F75],
        &[0x4FACFE, 0x00F2FE],
        &[0x1FA2FF, 0x12D8FA, 0xA6FFCB],
        &[0x43CEA2, 0x185A9D],
        &[0x11998E, 0x38EF7D],
        &[0x134E5E, 0x71B280],
        &[0x1A2980, 0x26D0CE],
        &[0x4776E6, 0x8E54E9],
        &[0xC33764, 0x1D2671],
        &[0x30CFD0, 0x330867],
        &[0xFC466B, 0x3F5EFB],
        &[0x12C2E9, 0xC471ED, 0xF64F59],
        &[0x00DBDE, 0xFC00FF],
        &[0x0F2027, 0x203A43, 0x2C5364],
        &[0x000428, 0x004E92],
        &[0xC31432, 0x240B36],
        &[0x03001E, 0x7303C0, 0xEC38BC, 0xFDEFF9],
        &[0xBDC3C7, 0x2C3E50],
        &[0x434343, 0x000000],
    ];
    PRESETS.iter().map(|p| p.iter().map(|&v| hex(v)).collect()).collect()
}

/// A small random source (SplitMix64).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// Seeded from the clock.
    pub fn from_time() -> Self {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        Rng(t)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..1`.
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, r: &RangeInclusive<f64>) -> f64 {
        r.start() + self.unit() * (r.end() - r.start())
    }

    fn sign(&mut self) -> f64 {
        if self.next() & 1 == 0 { 1.0 } else { -1.0 }
    }
}

struct Strategy {
    weight: f64,
    min_color_count: usize,
    hue_step: RangeInclusive<f64>,
    hue_step_per_stop: bool,
    lightness_travel: RangeInclusive<f64>,
    preferred_lightness: Option<RangeInclusive<f64>>,
    preferred_intensity: Option<RangeInclusive<f64>>,
    stop_lightness_bounds: Option<RangeInclusive<f64>>,
    intensity_jitter: f64,
}

fn strategies() -> [Strategy; 6] {
    let s = |weight, hue_step, lightness_travel, intensity_jitter| Strategy {
        weight,
        min_color_count: 1,
        hue_step,
        hue_step_per_stop: false,
        lightness_travel,
        preferred_lightness: None,
        preferred_intensity: None,
        stop_lightness_bounds: None,
        intensity_jitter,
    };
    [
        s(0.26, 25.0..=75.0, 0.06..=0.16, 0.08),
        Strategy {
            preferred_intensity: Some(0.6..=0.95),
            ..s(0.2, 80.0..=135.0, 0.08..=0.2, 0.08)
        },
        Strategy {
            preferred_lightness: Some(0.45..=0.62),
            ..s(0.16, 5.0..=30.0, 0.3..=0.55, 0.08)
        },
        Strategy {
            preferred_lightness: Some(0.18..=0.4),
            preferred_intensity: Some(0.55..=0.9),
            stop_lightness_bounds: Some(0.06..=0.6),
            ..s(0.16, 10.0..=95.0, 0.15..=0.38, 0.1)
        },
        Strategy {
            min_color_count: 3,
            hue_step_per_stop: true,
            preferred_lightness: Some(0.42..=0.6),
            preferred_intensity: Some(0.7..=0.95),
            stop_lightness_bounds: Some(0.08..=0.97),
            ..s(0.14, 30.0..=85.0, 0.35..=0.8, 0.15)
        },
        Strategy {
            preferred_intensity: Some(0.04..=0.25),
            stop_lightness_bounds: Some(0.15..=0.95),
            ..s(0.08, 0.0..=30.0, 0.1..=0.45, 0.05)
        },
    ]
}

fn pick<'a, T>(items: &[&'a T], weight: impl Fn(&T) -> f64, rng: &mut Rng) -> &'a T {
    let total: f64 = items.iter().map(|i| weight(i)).sum();
    let mut r = rng.unit() * total;
    for item in items {
        r -= weight(item);
        if r < 0.0 {
            return item;
        }
    }
    items[items.len() - 1]
}

/// A pleasant random gradient of 2–5 stops.
pub fn random_gradient(rng: &mut Rng) -> Vec<Color> {
    let counts = [(0.55, 2usize), (0.25, 3), (0.12, 4), (0.08, 5)];
    let count = pick(&counts.iter().collect::<Vec<_>>(), |c| c.0, rng).1;
    random_colors(rng, count)
}

/// A pleasant random solid colour (the gradient generator with one stop).
pub fn random_color(rng: &mut Rng) -> Color {
    random_colors(rng, 1)[0]
}

/// `count` colours that go together, from the gradient strategies.
fn random_colors(rng: &mut Rng, count: usize) -> Vec<Color> {
    const AVOIDED_DARK: RangeInclusive<f64> = 80.0..=150.0;
    let all = strategies();
    let fitting: Vec<&Strategy> = all.iter().filter(|s| count >= s.min_color_count).collect();
    let strategy = pick(&fitting, |s| s.weight, rng);
    let bases = [
        (0.35, 0.74..=0.9, 0.4..=0.7),
        (0.4, 0.58..=0.74, 0.7..=1.0),
        (0.25, 0.33..=0.5, 0.55..=0.9),
    ];
    let base = pick(&bases.iter().collect::<Vec<_>>(), |b| b.0, rng);
    let lightness = rng.range(strategy.preferred_lightness.as_ref().unwrap_or(&base.1));
    let intensity = rng.range(strategy.preferred_intensity.as_ref().unwrap_or(&base.2));
    let is_avoided = |l: f64, h: f64| l < 0.5 && AVOIDED_DARK.contains(&h);
    let span = AVOIDED_DARK.end() - AVOIDED_DARK.start();
    let base_hue = if lightness >= 0.5 {
        rng.unit() * 360.0
    } else {
        (AVOIDED_DARK.end() + rng.unit() * (360.0 - span)) % 360.0
    };

    // Lightness travels across the stops, limited so it stays within bounds.
    let bounds = strategy.stop_lightness_bounds.clone().unwrap_or(0.18..=0.94);
    let room = (lightness - bounds.start()).min(bounds.end() - lightness).max(0.0) * 2.0;
    let travel = rng.range(&strategy.lightness_travel).min(room) * rng.sign();
    let stops: Vec<f64> = (0..count)
        .map(|i| {
            let f = if count == 1 { 0.5 } else { i as f64 / (count - 1) as f64 };
            (lightness + (f - 0.5) * travel).clamp(0.05, 0.97)
        })
        .collect();

    let per_step = if strategy.hue_step_per_stop { 1.0 } else { 1.0 / (count.max(2) - 1) as f64 };
    let mut step = rng.range(&strategy.hue_step) * per_step * rng.sign();
    let hits = |s: f64| (0..count).any(|i| is_avoided(stops[i], (base_hue + i as f64 * s).rem_euclid(360.0)));
    if hits(step) && !hits(-step) {
        step = -step;
    }
    (0..count)
        .map(|i| {
            let h = (base_hue + i as f64 * step).rem_euclid(360.0);
            let jitter = strategy.intensity_jitter;
            let j = (intensity + (rng.unit() * 2.0 - 1.0) * jitter).clamp(0.02, 1.0);
            let l = stops[i];
            rgb(Lch { l, c: j * max_chroma(l, h), h }, 1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rotates() {
        let c = hex(0x4776E6);
        let back = rgb(lch(c), 1.0);
        assert!((back.r - c.r).abs() < 1e-6 && (back.b - c.b).abs() < 1e-6);
        let rotated = rotate(&default_gradient(), 120.0);
        assert!((hue(&rotated) - 120.0).abs() < 1.0);
        let mut rng = Rng::new(7);
        for _ in 0..200 {
            let g = random_gradient(&mut rng);
            assert!((2..=5).contains(&g.len()));
            assert!(g.iter().all(|c| (0.0..=1.0).contains(&c.r)));
            let c = random_color(&mut rng);
            assert!((0.0..=1.0).contains(&c.g));
        }
        // Rotating keeps each stop's chroma relative to the gamut's edge.
        let g = default_gradient();
        let before = lch(g[0]);
        let r = lch(rotate(&g, 200.0)[0]);
        let rel = |p: Lch| p.c / max_chroma(p.l, p.h);
        assert!((rel(before) - rel(r)).abs() < 0.02, "{} vs {}", rel(before), rel(r));
    }
}
