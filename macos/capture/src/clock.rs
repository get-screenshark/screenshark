//! Media timestamps on the recording's host clock. ScreenCaptureKit and AVFoundation stamp
//! samples on CoreMedia's host time clock (`mach_absolute_time`), which stops while the Mac
//! sleeps; the `capture` crate's [`now`] doesn't. Each conversion reads both clocks, so the
//! two stay matched across sleep.

use objc2_core_media::{CMClock, CMTime};
use screenshark_capture::now;

/// Host seconds ([`now`]'s clock) for a CoreMedia host time.
pub fn host_from_media(time: CMTime) -> f64 {
    // SAFETY: plain C calls on CoreMedia's shared host clock.
    let (media_now, t) = unsafe { (CMClock::host_time_clock().time().seconds(), time.seconds()) };
    now() - (media_now - t)
}
