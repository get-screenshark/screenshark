//! Automatic zooms and typing speed-up.

use screenshark_core as core;

use crate::types::*;

#[derive(uniffi::Record)]
pub struct CoreAutoZoomOptions {
    pub lead_in: f64,
    pub hold: f64,
    pub merge_gap: f64,
    pub ignore_before_end: f64,
    pub end_guard: f64,
    pub scale: f64,
}

/// Zoom ranges proposed around clicks.
#[uniffi::export]
pub fn auto_zooms(
    clicks: Vec<CoreClick>,
    duration: f64,
    options: CoreAutoZoomOptions,
) -> Vec<CoreZoom> {
    let clicks: Vec<core::Click> = clicks.iter().map(Into::into).collect();
    let options = core::AutoZoomOptions {
        lead_in: options.lead_in,
        hold: options.hold,
        merge_gap: options.merge_gap,
        ignore_before_end: options.ignore_before_end,
        end_guard: options.end_guard,
        scale: options.scale,
    };
    core::auto_edits::auto_zooms(&clicks, duration, &options)
        .iter()
        .map(Into::into)
        .collect()
}

/// Runs of continuous typing.
#[uniffi::export]
pub fn detect_typing(keys: Vec<f64>) -> Vec<CoreRange> {
    ranges_out(core::auto_edits::detect_typing(&keys))
}

/// Plays `range` at `speed`, splitting clips at its edges.
#[uniffi::export]
pub fn apply_speed_up(clips: Vec<CoreClip>, range: CoreRange, speed: f64) -> Vec<CoreClip> {
    clips_out(&core::auto_edits::apply_speed_up(
        &clips_in(&clips),
        range.into(),
        speed,
    ))
}

/// Typing runs not already sped up.
#[uniffi::export]
pub fn typing_suggestions(keys: Vec<f64>, clips: Vec<CoreClip>) -> Vec<CoreRange> {
    ranges_out(core::auto_edits::typing_suggestions(
        &keys,
        &clips_in(&clips),
    ))
}
