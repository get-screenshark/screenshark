//! System timestamps to host time. Capture frames (`SystemRelativeTime`) and audio packets
//! (`qpcPosition`) carry `QueryPerformanceCounter` time in 100 ns units; host time is
//! [`now`](screenshark_capture::now), which reads the same counter. A timestamp is
//! placed by its age: host = now − (counter now − timestamp).

use std::sync::OnceLock;

use screenshark_capture::now;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn frequency() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: writes one i64; never fails on Windows XP and later.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1)
    })
}

/// The performance counter now, in 100 ns units.
pub fn counter_100ns() -> i64 {
    let mut c = 0i64;
    // SAFETY: writes one i64; never fails on Windows XP and later.
    let _ = unsafe { QueryPerformanceCounter(&mut c) };
    let f = frequency();
    // Split to avoid overflow: whole seconds, then the remainder.
    (c / f) * 10_000_000 + (c % f) * 10_000_000 / f
}

/// Host time of a counter timestamp in 100 ns units; `None` if it's implausible (zero, or
/// more than a second away), so callers fall back to the arrival time.
pub fn host_from_100ns(t: i64) -> Option<f64> {
    if t <= 0 {
        return None;
    }
    let age = (counter_100ns() - t) as f64 / 1e7;
    (-0.05..1.0).contains(&age).then(|| now() - age.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_timestamps_land_just_before_now() {
        let t = counter_100ns() - 200_000; // 20 ms ago
        let host = host_from_100ns(t).unwrap();
        let age = now() - host;
        assert!((age - 0.02).abs() < 0.01, "{age}");
        assert_eq!(host_from_100ns(0), None);
        assert_eq!(host_from_100ns(counter_100ns() - 50_000_000), None);
    }
}
