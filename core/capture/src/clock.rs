//! The shared timebase of a recording: host timestamps (seconds on the monotonic clock) to
//! recording time with pauses removed.

use std::sync::Mutex;

/// Seconds on the monotonic clock (`CLOCK_MONOTONIC`, which PipeWire timestamps also use).
#[cfg(unix)]
pub fn now() -> f64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

/// Seconds on the monotonic clock (`QueryPerformanceCounter`, which `Instant` reads on
/// Windows), counted from the first call plus one. System timestamps (capture frames, audio
/// packets) are QPC values too: the Windows capture crate places them by their age.
#[cfg(windows)]
pub fn now() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
        + 1.0
}

#[derive(Debug, Default)]
struct State {
    start: Option<f64>,
    paused_at: Option<f64>,
    paused_total: f64,
    /// Completed pauses: `(start, end, total paused before it)`. Samples inside them are
    /// dropped even if they arrive after the resume.
    pauses: Vec<(f64, f64, f64)>,
}

/// Converts host timestamps to recording time, as every stream of a recording shares it.
#[derive(Debug, Default)]
pub struct RecordingClock {
    state: Mutex<State>,
}

impl RecordingClock {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn start(&self, host: f64) {
        self.state().start = Some(host);
    }

    pub fn is_running(&self) -> bool {
        let s = self.state();
        s.start.is_some() && s.paused_at.is_none()
    }

    pub fn pause(&self, host: f64) {
        let mut s = self.state();
        if s.paused_at.is_none() {
            s.paused_at = Some(host);
        }
    }

    pub fn resume(&self, host: f64) {
        let mut s = self.state();
        if let Some(p) = s.paused_at.take() {
            let before = s.paused_total;
            s.pauses.push((p, host, before));
            s.paused_total += host - p;
        }
    }

    /// Recording time of a host timestamp; `None` before the start or during a pause.
    pub fn recording_time(&self, host: f64) -> Option<f64> {
        let s = self.state();
        let start = s.start?;
        if host < start || s.paused_at.is_some_and(|p| host >= p) {
            return None;
        }
        // Late samples are timed with the pause total that applied when they were captured.
        let mut offset = s.paused_total;
        for &(ps, pe, before) in s.pauses.iter().rev() {
            if host >= pe {
                break;
            }
            if host >= ps {
                return None;
            }
            offset = before;
        }
        Some(host - start - offset)
    }

    /// Recording time at `host`, a pause counting as frozen time.
    pub fn elapsed(&self, host: f64) -> f64 {
        let s = self.state();
        let Some(start) = s.start else {
            return 0.0;
        };
        let end = s.paused_at.unwrap_or(host);
        (end - start - s.paused_total).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_are_removed() {
        let c = RecordingClock::new();
        assert_eq!(c.recording_time(5.0), None);
        c.start(10.0);
        assert_eq!(c.recording_time(9.0), None);
        assert_eq!(c.recording_time(12.0), Some(2.0));
        c.pause(13.0);
        assert_eq!(c.recording_time(14.0), None);
        assert_eq!(c.elapsed(20.0), 3.0);
        c.resume(20.0);
        assert_eq!(c.recording_time(21.0), Some(4.0));
        // A sample captured before the pause but arriving late keeps its time.
        assert_eq!(c.recording_time(12.5), Some(2.5));
        // One captured during the pause is dropped.
        assert_eq!(c.recording_time(15.0), None);
        assert!(c.is_running());
    }

    #[test]
    fn monotonic_now() {
        let a = now();
        let b = now();
        assert!(b >= a && a > 0.0);
    }
}
