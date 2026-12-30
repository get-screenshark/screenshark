//! Springs, animated values, sampled tracks and viewports.

use serde::{Deserialize, Serialize};

use crate::geometry::{Point, Rect, clamp};

/// User-facing spring parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpringParams {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
}

impl SpringParams {
    /// The standard spring `(125, 12, 1.5)`.
    pub const STANDARD: SpringParams = SpringParams {
        stiffness: 125.0,
        damping: 12.0,
        mass: 1.5,
    };

    /// Creates spring parameters.
    pub const fn new(stiffness: f64, damping: f64, mass: f64) -> Self {
        Self {
            stiffness,
            damping,
            mass,
        }
    }

    /// Converts to a full configuration using the default clamp and precision.
    pub const fn config(self) -> SpringConfig {
        SpringConfig::new(self.stiffness, self.damping, self.mass)
    }
}

impl Default for SpringParams {
    fn default() -> Self {
        Self::STANDARD
    }
}

impl From<SpringParams> for SpringConfig {
    fn from(p: SpringParams) -> Self {
        p.config()
    }
}

/// A complete spring configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringConfig {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
    /// Suppress overshoot when closing in quickly.
    pub clamp: bool,
    /// Relative tolerance for coming to rest.
    pub precision: f64,
}

impl SpringConfig {
    /// Jumps straight to the target.
    pub const INSTANT: SpringConfig = SpringConfig::new(1.0, 1.0, 0.0);

    /// Creates a configuration with `clamp = true` and `precision = 0.002`.
    pub const fn new(stiffness: f64, damping: f64, mass: f64) -> Self {
        Self {
            stiffness,
            damping,
            mass,
            clamp: true,
            precision: 0.002,
        }
    }

    /// Simulated time (ms) to travel from 0 to 1000 and come to rest.
    pub fn settle_ms(&self) -> f64 {
        let (k, c, m) = (self.stiffness, self.damping, self.mass);
        if m <= 0.0 {
            return 0.0;
        }
        let goal = 1000.0;
        let tol = 1000.0 * self.precision;
        let dt = if (1.0 / 60.0) * (k / m).sqrt().max(c / m) <= 0.5 {
            1000.0 / 60.0
        } else {
            1.0
        };
        let mut x = 0.0_f64;
        let mut v = 1e-6_f64;
        let mut total = 0.0;
        while x != goal && v != 0.0 {
            v += ((-(x - goal) * k - v * c) / m) * dt / 1000.0;
            x += v * dt / 1000.0;
            if v.abs() < tol && (x - goal).abs() < tol {
                x = goal;
                v = 0.0;
            }
            total += dt;
            if total > 20000.0 {
                break;
            }
        }
        total
    }

    /// A faster copy of this spring that settles within `budget_ms`; a budget of two frames
    /// (33.3 ms) or less jumps instead.
    pub fn fit_within(&self, budget_ms: f64) -> SpringConfig {
        if budget_ms > 0.0 && budget_ms <= 33.3 {
            return SpringConfig::INSTANT;
        }
        let settle = self.settle_ms();
        if settle <= budget_ms || budget_ms <= 0.0 {
            return *self;
        }
        let r = settle / budget_ms;
        SpringConfig {
            stiffness: self.stiffness * r * r,
            damping: self.damping * r,
            ..*self
        }
    }
}

/// A scalar animated by a spring with 1 ms sub-steps.
#[derive(Debug, Clone)]
pub struct AnimatedScalar {
    value: f64,
    velocity: f64,
    target: f64,
    config: SpringConfig,
    tolerance: f64,
    resting: bool,
    settle_cache: Option<(SpringConfig, f64)>,
}

impl AnimatedScalar {
    /// Creates a resting scalar at `value`.
    pub fn new(value: f64, config: SpringConfig) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            config,
            tolerance: 1.0,
            resting: true,
            settle_cache: None,
        }
    }

    /// Current value.
    pub fn value(&self) -> f64 {
        self.value
    }
    /// Current velocity (units per second).
    pub fn velocity(&self) -> f64 {
        self.velocity
    }
    /// Current target.
    pub fn target(&self) -> f64 {
        self.target
    }
    /// Whether the scalar has come to rest.
    pub fn is_resting(&self) -> bool {
        self.resting
    }
    /// Configuration in force.
    pub fn config(&self) -> SpringConfig {
        self.config
    }
    /// Replaces the configuration (the tolerance is kept).
    pub fn set_config(&mut self, config: SpringConfig) {
        self.config = config;
    }

    /// Retargets the spring.
    pub fn set_target(&mut self, t: f64) {
        if t == self.target {
            return;
        }
        self.target = t;
        self.tolerance = (self.value - t).abs().max(1.0) * self.config.precision;
        self.resting = false;
    }

    fn settle_ms(&mut self) -> f64 {
        if let Some((cfg, ms)) = self.settle_cache
            && cfg == self.config
        {
            return ms;
        }
        let ms = self.config.settle_ms();
        self.settle_cache = Some((self.config, ms));
        ms
    }

    fn snap(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
        self.resting = true;
    }

    /// Advances the simulation by `delta_ms` milliseconds.
    pub fn advance(&mut self, delta_ms: f64) {
        if self.resting || delta_ms <= 0.0 {
            return;
        }
        let SpringConfig {
            stiffness: k,
            damping: c,
            mass: m,
            ..
        } = self.config;
        if m == 0.0 || delta_ms >= self.settle_ms() {
            self.snap();
            return;
        }
        let gap = self.target - self.value;
        let mut c_eff = c;
        if self.config.clamp
            && self.velocity * gap > 0.0
            && self.velocity.abs() > gap.abs() * (k / m).sqrt()
        {
            c_eff = c.max(2.0 * (m * k).sqrt());
        }
        let n = (delta_ms.ceil() as i64).max(1);
        for i in 1..=n {
            let fi = i as f64;
            let h = (if fi > delta_ms { fi - delta_ms } else { 1.0 }) / 1000.0;
            let a = (-(self.value - self.target) * k - self.velocity * c_eff) / m;
            self.velocity += a * h;
            self.value += self.velocity * h;
            if self.velocity.abs() < self.tolerance
                && (self.value - self.target).abs() < self.tolerance
            {
                self.snap();
                return;
            }
        }
    }
}

/// A simple spring integrated in fixed 1/480 s steps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedStepSpring {
    pub params: SpringParams,
    pub value: f64,
    pub velocity: f64,
}

impl FixedStepSpring {
    /// Creates a spring at rest at `value`.
    pub fn new(params: SpringParams, value: f64) -> Self {
        Self {
            params,
            value,
            velocity: 0.0,
        }
    }

    /// Jumps to `v` and stops.
    pub fn reset(&mut self, v: f64) {
        self.value = v;
        self.velocity = 0.0;
    }

    /// Steps toward `target` for `dt_seconds`.
    pub fn step(&mut self, target: f64, dt_seconds: f64) {
        let SpringParams {
            stiffness: k,
            damping: c,
            mass: m,
        } = self.params;
        let mut remaining = dt_seconds;
        while remaining > 1e-9 {
            let h = (1.0 / 480.0_f64).min(remaining);
            let force = -k * (self.value - target) - c * self.velocity;
            self.velocity += force / m * h;
            self.value += self.velocity * h;
            remaining -= h;
        }
    }
}

/// Values that can be linearly interpolated.
pub trait Lerp: Sized {
    /// `a + (b − a) × u`, per component.
    fn lerp(a: &Self, b: &Self, u: f64) -> Self;
}

impl Lerp for f64 {
    fn lerp(a: &Self, b: &Self, u: f64) -> Self {
        a + (b - a) * u
    }
}

impl Lerp for Point {
    fn lerp(a: &Self, b: &Self, u: f64) -> Self {
        Point::new(f64::lerp(&a.x, &b.x, u), f64::lerp(&a.y, &b.y, u))
    }
}

impl Lerp for Rect {
    fn lerp(a: &Self, b: &Self, u: f64) -> Self {
        Rect::new(
            f64::lerp(&a.x, &b.x, u),
            f64::lerp(&a.y, &b.y, u),
            f64::lerp(&a.w, &b.w, u),
            f64::lerp(&a.h, &b.h, u),
        )
    }
}

/// A function of time stored as evenly spaced samples.
#[derive(Debug, Clone, PartialEq)]
pub struct SampledTrack<T> {
    pub start: f64,
    pub rate: f64,
    /// Never empty.
    pub samples: Vec<T>,
}

impl<T: Lerp + Clone> SampledTrack<T> {
    /// Samples `f` from `from` to `to` at `rate` Hz.
    pub fn sample(from: f64, to: f64, rate: f64, mut f: impl FnMut(f64) -> T) -> Self {
        let count = (((to - from) * rate).ceil() + 1.0).max(2.0) as usize;
        let samples = (0..count).map(|j| f(from + j as f64 / rate)).collect();
        Self {
            start: from,
            rate,
            samples,
        }
    }

    /// Time of the last sample.
    pub fn end(&self) -> f64 {
        self.start + (self.samples.len() as f64 - 1.0) / self.rate
    }

    /// Interpolated value at `t`, held at the ends.
    pub fn value_at(&self, t: f64) -> T {
        let f = (t - self.start) * self.rate;
        if f <= 0.0 {
            return self.samples[0].clone();
        }
        let count = self.samples.len();
        let i = f.trunc();
        if i >= (count - 1) as f64 {
            return self.samples[count - 1].clone();
        }
        let idx = i as usize;
        T::lerp(&self.samples[idx], &self.samples[idx + 1], f - i)
    }
}

/// A normalized view into the recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub center: Point,
    pub scale: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Viewport {
    /// Whole recording, unzoomed.
    pub const IDENTITY: Viewport = Viewport {
        center: Point::new(0.5, 0.5),
        scale: 1.0,
    };

    /// The visible normalized square.
    pub fn rect(&self) -> Rect {
        let w = 1.0 / self.scale;
        Rect::new(self.center.x - w / 2.0, self.center.y - w / 2.0, w, w)
    }

    /// The viewport with its centre kept inside the recording.
    pub fn clamped(&self) -> Viewport {
        let half = 0.5 / self.scale.max(1.0);
        let cl = |c: f64| clamp(c, half, 1.0 - half);
        Viewport {
            center: Point::new(cl(self.center.x), cl(self.center.y)),
            scale: self.scale,
        }
    }
}

impl Lerp for Viewport {
    fn lerp(a: &Self, b: &Self, u: f64) -> Self {
        Viewport {
            center: Point::lerp(&a.center, &b.center, u),
            scale: f64::lerp(&a.scale, &b.scale, u),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_spring_jumps() {
        let mut s = AnimatedScalar::new(0.0, SpringConfig::INSTANT);
        s.set_target(10.0);
        s.advance(1.0);
        assert_eq!(s.value(), 10.0);
        assert!(s.is_resting());
        assert_eq!(SpringConfig::INSTANT.settle_ms(), 0.0);
    }

    #[test]
    fn fitting_into_two_frames_jumps() {
        let s = SpringConfig::new(1000.0, 40.0, 1.0);
        assert_eq!(s.fit_within(33.3), SpringConfig::INSTANT);
        assert_ne!(s.fit_within(40.0), SpringConfig::INSTANT);
    }

    #[test]
    fn spring_comes_to_rest() {
        let mut s = AnimatedScalar::new(0.0, SpringParams::STANDARD.config());
        s.set_target(100.0);
        for _ in 0..600 {
            s.advance(1000.0 / 60.0);
        }
        assert!(s.is_resting());
        assert_eq!(s.value(), 100.0);
    }

    #[test]
    fn sampled_track_holds_ends() {
        let t = SampledTrack::sample(0.0, 1.0, 10.0, |x| x * 2.0);
        assert_eq!(t.samples.len(), 11);
        assert_eq!(t.value_at(-1.0), 0.0);
        assert_eq!(t.value_at(5.0), 2.0);
        assert!((t.value_at(0.25) - 0.5).abs() < 1e-12);
    }
}
