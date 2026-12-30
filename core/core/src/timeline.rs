//! Clips and the mapping between output time and source time.

use uuid::Uuid;

use crate::geometry::clamp;

/// Speeds offered in the editor.
pub const OFFERED_SPEEDS: [f64; 13] = [
    0.5, 0.75, 1.0, 1.2, 1.4, 1.6, 1.8, 2.0, 3.0, 4.0, 8.0, 16.0, 24.0,
];

/// A closed range of time `[lo, hi]` in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TimeRange {
    pub lo: f64,
    pub hi: f64,
}

impl TimeRange {
    /// Creates a range.
    pub const fn new(lo: f64, hi: f64) -> Self {
        Self { lo, hi }
    }
}

/// A kept piece of the recording, in source seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    pub volume: f64,
    pub system_volume: f64,
    pub hide_cursor: bool,
    pub disable_smoothing: bool,
    /// Recording seconds trimmed off its start and end (what restoring each edge brings back).
    pub trimmed_start: f64,
    pub trimmed_end: f64,
}

impl Clip {
    /// A clip with default settings and a fresh id.
    pub fn new(start: f64, end: f64) -> Self {
        Self {
            id: Uuid::new_v4(),
            start,
            end,
            speed: 1.0,
            volume: 1.0,
            system_volume: 1.0,
            hide_cursor: false,
            disable_smoothing: false,
            trimmed_start: 0.0,
            trimmed_end: 0.0,
        }
    }

    /// Builder-style speed setter.
    pub fn with_speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    /// Length of the clip in output seconds.
    pub fn output_duration(&self) -> f64 {
        (self.end - self.start) / self.speed
    }

    /// Whether the clip overlaps the open interval `(lo, hi)`: `end > lo && start < hi`.
    pub fn overlaps(&self, lo: f64, hi: f64) -> bool {
        self.end > lo && self.start < hi
    }

    /// A copy of this clip with a fresh id.
    pub fn with_new_id(&self) -> Self {
        Self {
            id: Uuid::new_v4(),
            ..self.clone()
        }
    }

    fn is_valid(&self) -> bool {
        self.end > self.start && self.speed > 0.0
    }
}

/// A valid clip placed on the output timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub clip: Clip,
    pub output_start: f64,
    pub output_end: f64,
}

impl Segment {
    /// Output length of the segment.
    pub fn output_duration(&self) -> f64 {
        self.clip.output_duration()
    }
}

/// The output timeline built from an ordered clip list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Timeline {
    pub segments: Vec<Segment>,
    pub duration: f64,
}

impl Timeline {
    /// Lays out the valid clips back to back.
    pub fn new(clips: &[Clip]) -> Self {
        let mut segments = Vec::new();
        let mut total = 0.0;
        for clip in clips.iter().filter(|c| c.is_valid()) {
            let output_start = total;
            let output_end = output_start + clip.output_duration();
            segments.push(Segment {
                clip: clip.clone(),
                output_start,
                output_end,
            });
            total += clip.output_duration();
        }
        Self {
            segments,
            duration: total,
        }
    }

    /// Index of the segment playing at output time `t`.
    pub fn segment_index_at_output(&self, t: f64) -> Option<usize> {
        if self.segments.is_empty() {
            return None;
        }
        Some(
            self.segments
                .iter()
                .position(|s| t < s.output_end)
                .unwrap_or(self.segments.len() - 1),
        )
    }

    /// The segment playing at output time `t`.
    pub fn segment_at_output(&self, t: f64) -> Option<&Segment> {
        self.segment_index_at_output(t).map(|i| &self.segments[i])
    }

    /// Source time shown at output time `t`.
    pub fn source_time(&self, t: f64) -> f64 {
        match self.segment_at_output(t) {
            None => t,
            Some(seg) => {
                let local = clamp(t - seg.output_start, 0.0, seg.output_duration());
                seg.clip.start + local * seg.clip.speed
            }
        }
    }

    /// Output time at which source time `s` is shown, or `None` if it was cut.
    pub fn output_time(&self, s: f64) -> Option<f64> {
        self.segments
            .iter()
            .find(|seg| seg.clip.start <= s && s <= seg.clip.end)
            .map(|seg| seg.output_start + (s - seg.clip.start) / seg.clip.speed)
    }

    /// Like [`output_time`](Self::output_time) but snaps cut moments to the nearest clip edge.
    pub fn nearest_output_time(&self, s: f64) -> f64 {
        if let Some(t) = self.output_time(s) {
            return t;
        }
        let mut best: Option<(f64, f64)> = None;
        for seg in &self.segments {
            for (src, out) in [
                (seg.clip.start, seg.output_start),
                (seg.clip.end, seg.output_end),
            ] {
                let d = (src - s).abs();
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, out));
                }
            }
        }
        best.map_or(0.0, |(_, out)| out)
    }
}

/// Splits the first clip strictly containing `t` (with 50 ms margins) in two.
/// Returns whether a split happened.
pub fn split(clips: &mut Vec<Clip>, t: f64) -> bool {
    let Some(i) = clips
        .iter()
        .position(|c| t > c.start + 0.05 && t < c.end - 0.05)
    else {
        return false;
    };
    let mut second = clips[i].clone();
    second.start = t;
    second.id = Uuid::new_v4();
    // Each part keeps the trim of its own outer edge.
    second.trimmed_start = 0.0;
    clips[i].end = t;
    clips[i].trimmed_end = 0.0;
    clips.insert(i + 1, second);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_both_ways() {
        let clips = vec![Clip::new(0.0, 2.0), Clip::new(5.0, 9.0).with_speed(2.0)];
        let tl = Timeline::new(&clips);
        assert_eq!(tl.duration, 4.0);
        assert_eq!(tl.source_time(3.0), 7.0);
        assert_eq!(tl.output_time(7.0), Some(3.0));
        assert_eq!(tl.output_time(3.0), None);
        assert_eq!(tl.nearest_output_time(4.0), 2.0);
    }

    #[test]
    fn split_respects_margins() {
        let mut clips = vec![Clip::new(0.0, 1.0)];
        assert!(!split(&mut clips, 0.04));
        assert!(split(&mut clips, 0.5));
        assert_eq!(clips.len(), 2);
        assert_eq!((clips[0].end, clips[1].start), (0.5, 0.5));
        assert_ne!(clips[0].id, clips[1].id);
    }
}
