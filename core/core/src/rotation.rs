//! Cursor rotation tracks: tilt and follow.

use std::f64::consts::PI;

use crate::geometry::clamp;

/// A pointer position at a time; the only inputs rotation tracks use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimedPoint {
    pub t: f64,
    pub x: f64,
    pub y: f64,
}

/// One rotation keyframe (source seconds, radians clockwise).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub t: f64,
    pub value: f64,
}

/// Converts degrees to radians as `d × π / 180`.
pub fn radians(d: f64) -> f64 {
    d * PI / 180.0
}

const SUBSTEP_MS: f64 = 16.0;
const CALM_SECONDS: f64 = 0.5;
const TELEPORT_SPEED: f64 = 15.0;

const TILT_SMOOTHING_MS: f64 = 120.0;
const TILT_DEG_PER_SPEED: f64 = 12.0;
const TILT_MAX_DEG: f64 = 20.0;
const TILT_WIND_DOWN_MS: f64 = 720.0;

const FOLLOW_NEUTRAL_DEG: f64 = -112.5;
const FOLLOW_LIMIT_DEG: f64 = 135.0;
const FOLLOW_RATE_DEG_PER_MS: f64 = 0.4;
const FOLLOW_ALIGNMENT: f64 = 0.00005;
const FOLLOW_SPEED_CAP: f64 = 3.0;
const FOLLOW_DAMPING_MS: f64 = 100.0;
const FOLLOW_MIN_TRAVEL: f64 = 4.0;
const FOLLOW_WIND_DOWN_MS: f64 = 800.0;

/// A piecewise-linear rotation track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RotationTrack {
    pub keyframes: Vec<Keyframe>,
}

impl RotationTrack {
    /// Rotation at time `t`.
    pub fn value_at(&self, t: f64) -> f64 {
        value_at(&self.keyframes, t)
    }

    /// Builds a tilt track leaning with horizontal speed.
    pub fn tilt(points: &[TimedPoint], ratio: f64) -> Self {
        if points.is_empty() || ratio == 0.0 {
            return Self::default();
        }
        let angle = |v: f64| {
            radians(clamp(
                v * TILT_DEG_PER_SPEED * ratio,
                -TILT_MAX_DEG,
                TILT_MAX_DEG,
            ))
        };
        let first = first_useful_index(points);
        let count = points.len();

        let mut vel = 0.0;
        if first >= 1 && first - 1 < count {
            let base = points[first - 1];
            for (i, p) in points.iter().enumerate().skip(first) {
                let dt = (p.t - base.t) * 1000.0;
                if dt >= TILT_SMOOTHING_MS || i == count - 1 {
                    vel = if dt > 0.0 { (p.x - base.x) / dt } else { 0.0 };
                    break;
                }
            }
        }

        let mut keys = vec![Keyframe {
            t: points[0].t,
            value: angle(vel),
        }];
        let mut run = |keys: &mut Vec<Keyframe>, t0: f64, ms: f64, goal: f64| {
            let (steps, dt) = substeps(ms);
            let k = 1.0 - (-dt / TILT_SMOOTHING_MS).exp();
            for i in 1..=steps {
                vel += (goal - vel) * k;
                keys.push(Keyframe {
                    t: t0 + i as f64 * dt / 1000.0,
                    value: angle(vel),
                });
            }
        };

        let mut prev = points[0];
        for (i, p) in points.iter().enumerate().skip(1) {
            let ms = (p.t - prev.t) * 1000.0;
            if ms > 0.0 {
                let goal = if i < first { 0.0 } else { (p.x - prev.x) / ms };
                run(&mut keys, prev.t, ms, goal);
            }
            prev = *p;
        }
        run(&mut keys, prev.t, TILT_WIND_DOWN_MS, 0.0);
        keys.push(Keyframe {
            t: prev.t + TILT_WIND_DOWN_MS / 1000.0,
            value: 0.0,
        });
        Self {
            keyframes: calm_start(keys),
        }
    }

    /// Builds a follow track turning the arrow toward the direction of travel.
    pub fn follow(points: &[TimedPoint]) -> Self {
        if points.is_empty() {
            return Self::default();
        }
        let neutral = radians(FOLLOW_NEUTRAL_DEG);
        let limit = radians(FOLLOW_LIMIT_DEG);
        let rate_limit = radians(FOLLOW_RATE_DEG_PER_MS);
        let wrap = |a: f64| ((a + PI) % (2.0 * PI) + 2.0 * PI) % (2.0 * PI) - PI;
        let first = first_useful_index(points);
        let count = points.len();

        let mut ang = 0.0_f64;
        if first >= 1 && first - 1 < count {
            let base = points[first - 1];
            for p in &points[first..] {
                if (p.x - base.x).hypot(p.y - base.y) >= FOLLOW_MIN_TRAVEL {
                    ang = clamp(
                        wrap((p.y - base.y).atan2(p.x - base.x) - neutral),
                        -limit,
                        limit,
                    );
                    break;
                }
            }
        }
        let mut w = 0.0_f64;
        let mut keys = vec![Keyframe {
            t: points[0].t,
            value: ang,
        }];

        let mut run = |keys: &mut Vec<Keyframe>, t0: f64, ms: f64, heading: Option<(f64, f64)>| {
            let (steps, dt) = substeps(ms);
            let damp = (-dt / FOLLOW_DAMPING_MS).exp();
            for i in 1..=steps {
                if let Some((heading, speed)) = heading {
                    let err = heading - (neutral + ang);
                    w += FOLLOW_ALIGNMENT * speed.min(FOLLOW_SPEED_CAP) * err.sin() * dt;
                }
                w *= damp;
                w = clamp(w, -rate_limit, rate_limit);
                ang += w * dt;
                if ang.abs() > limit {
                    ang = clamp(ang, -limit, limit);
                    w = 0.0;
                }
                keys.push(Keyframe {
                    t: t0 + i as f64 * dt / 1000.0,
                    value: ang,
                });
            }
            ang
        };

        let mut prev = points[0];
        let (mut dx, mut dy, mut travel_ms) = (0.0_f64, 0.0_f64, 0.0_f64);
        for (i, p) in points.iter().enumerate().skip(1) {
            let ms = (p.t - prev.t) * 1000.0;
            if ms > 0.0 {
                if i < first {
                    run(&mut keys, prev.t, ms, None);
                    prev = *p;
                    continue;
                }
                dx += p.x - prev.x;
                dy += p.y - prev.y;
                travel_ms += ms;
                let dist = dx.hypot(dy);
                if dist >= FOLLOW_MIN_TRAVEL {
                    run(
                        &mut keys,
                        prev.t,
                        ms,
                        Some((dy.atan2(dx), dist / travel_ms)),
                    );
                    dx = 0.0;
                    dy = 0.0;
                    travel_ms = 0.0;
                } else {
                    run(&mut keys, prev.t, ms, None);
                }
            }
            prev = *p;
        }
        let final_ang = run(&mut keys, prev.t, FOLLOW_WIND_DOWN_MS, None);
        keys.push(Keyframe {
            t: prev.t + FOLLOW_WIND_DOWN_MS / 1000.0,
            value: final_ang,
        });
        Self {
            keyframes: calm_start(keys),
        }
    }
}

fn value_at(keys: &[Keyframe], t: f64) -> f64 {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        return 0.0;
    };
    if t <= first.t {
        return first.value;
    }
    if t >= last.t {
        return last.value;
    }
    let mut lo = 0;
    let mut hi = keys.len() - 1;
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if keys[mid].t <= t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (a, b) = (keys[lo], keys[hi]);
    let u = if b.t > a.t {
        (t - a.t) / (b.t - a.t)
    } else {
        0.0
    };
    a.value + (b.value - a.value) * u
}

fn substeps(ms: f64) -> (u64, f64) {
    let steps = ((ms / SUBSTEP_MS).ceil() as u64).max(1);
    (steps, ms / steps as f64)
}

/// Index of the first point that is not a teleport.
fn first_useful_index(points: &[TimedPoint]) -> usize {
    if points.len() < 2 {
        return 1;
    }
    let (p0, p1) = (points[0], points[1]);
    let dt = (p1.t - p0.t) * 1000.0;
    if dt <= 0.0 {
        return 1;
    }
    if (p1.x - p0.x).hypot(p1.y - p0.y) / dt > TELEPORT_SPEED {
        2
    } else {
        1
    }
}

/// Holds the first half second steady.
fn calm_start(keys: Vec<Keyframe>) -> Vec<Keyframe> {
    if keys.len() < 2 {
        return keys;
    }
    let s = keys[0].t;
    let e = s + CALM_SECONDS;
    let held = value_at(&keys, e);
    let mut out = vec![
        Keyframe { t: s, value: held },
        Keyframe { t: e, value: held },
    ];
    out.extend(keys.into_iter().filter(|k| k.t > e));
    out
}
