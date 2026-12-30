//! Automatic edits: zooms around clicks and typing speed-ups.

use crate::model::{ZoomMode, ZoomRange};
use crate::pointer::Click;
use crate::timeline::{Clip, TimeRange};

/// Tuning for [`auto_zooms`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoZoomOptions {
    /// Start zooming this long before a click.
    pub lead_in: f64,
    /// Stay zoomed this long after it.
    pub hold: f64,
    /// Windows this close merge.
    pub merge_gap: f64,
    /// Ignore clicks this close to the end.
    pub ignore_before_end: f64,
    /// Zooms end at least this long before the end.
    pub end_guard: f64,
    /// Zoom scale.
    pub scale: f64,
}

impl Default for AutoZoomOptions {
    fn default() -> Self {
        Self {
            lead_in: 0.3,
            hold: 2.5,
            merge_gap: 2.5,
            ignore_before_end: 1.0,
            end_guard: 0.8,
            scale: 2.0,
        }
    }
}

/// Proposes cursor-following zooms around clicks of any button.
pub fn auto_zooms(clicks: &[Click], duration: f64, options: &AutoZoomOptions) -> Vec<ZoomRange> {
    let mut times: Vec<f64> = clicks
        .iter()
        .flat_map(|c| std::iter::once(c.t).chain(c.up_t))
        .filter(|&t| t < duration - options.ignore_before_end)
        .collect();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let mut windows: Vec<TimeRange> = times
        .iter()
        .map(|&t| {
            let ms = (t * 1000.0).floor() / 1000.0;
            TimeRange::new(
                (ms - options.lead_in).max(0.001),
                (ms + options.hold).min(duration - options.end_guard),
            )
        })
        .filter(|w| w.hi > w.lo)
        .collect();

    let mut changed = true;
    while changed && windows.len() > 1 {
        changed = false;
        let mut merged: Vec<TimeRange> = Vec::with_capacity(windows.len());
        for w in windows {
            match merged.last_mut() {
                Some(last) if last.hi + options.merge_gap >= w.lo => {
                    last.hi = w.hi;
                    changed = true;
                }
                _ => merged.push(w),
            }
        }
        windows = merged;
    }

    windows
        .into_iter()
        .map(|w| ZoomRange {
            scale: options.scale,
            mode: ZoomMode::FollowCursor,
            is_automatic: true,
            ..ZoomRange::new(w.lo, w.hi)
        })
        .collect()
}

/// Longest pause between key presses inside one typing run (s).
pub const TYPING_MAX_GAP: f64 = 0.5;
/// Shortest typing run worth speeding up (s).
pub const TYPING_MIN_DURATION: f64 = 1.0;
/// Slowest key rate that counts as typing (keys/s).
pub const TYPING_MIN_RATE: f64 = 2.0;
/// Speed-ups offered for typing.
pub const TYPING_SPEEDS: [f64; 6] = [1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
/// Default typing speed-up.
pub const TYPING_DEFAULT_SPEED: f64 = 3.0;

/// Finds runs of sustained typing in key press times.
pub fn detect_typing(keys: &[f64]) -> Vec<TimeRange> {
    let mut times = keys.to_vec();
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = times.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && times[j + 1] - times[j] < TYPING_MAX_GAP {
            j += 1;
        }
        let d = times[j] - times[i];
        if d >= TYPING_MIN_DURATION && (j - i + 1) as f64 / d >= TYPING_MIN_RATE {
            out.push(TimeRange::new(times[i], times[j]));
        }
        i = j + 1;
    }
    out
}

/// Plays `range` at `speed`, splitting the clips it touches.
pub fn apply_speed_up(clips: &[Clip], range: TimeRange, speed: f64) -> Vec<Clip> {
    let TimeRange { lo, hi } = range;
    let mut out = Vec::with_capacity(clips.len() + 2);
    for clip in clips {
        if !clip.overlaps(lo, hi) {
            out.push(clip.clone());
            continue;
        }
        let a = clip.start.max(lo);
        let b = clip.end.min(hi);
        // Each part keeps only the trim of the clip's edge it has.
        let left = a - clip.start > 0.05;
        let right = clip.end - b > 0.05;
        if left {
            out.push(Clip {
                end: a,
                trimmed_end: 0.0,
                ..clip.clone()
            });
        }
        out.push(Clip {
            start: a,
            end: b,
            speed,
            trimmed_start: if left { 0.0 } else { clip.trimmed_start },
            trimmed_end: if right { 0.0 } else { clip.trimmed_end },
            ..clip.with_new_id()
        });
        if right {
            out.push(Clip {
                start: b,
                trimmed_start: 0.0,
                ..clip.with_new_id()
            });
        }
    }
    out
}

/// Typing runs that touch clips, none of which is already sped up.
pub fn typing_suggestions(keys: &[f64], clips: &[Clip]) -> Vec<TimeRange> {
    detect_typing(keys)
        .into_iter()
        .filter(|r| {
            let mut touched = clips.iter().filter(|c| c.overlaps(r.lo, r.hi)).peekable();
            touched.peek().is_some() && touched.all(|c| c.speed <= 1.0)
        })
        .collect()
}
