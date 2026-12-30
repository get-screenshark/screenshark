//! Output size, camera layout, silences and faces.

use screenshark_core as core;

use crate::types::*;

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreAspectChoice {
    Auto,
    Wide16x9,
    Vertical9x16,
    Square,
    Classic4x3,
    Portrait3x4,
    Portrait4x5,
}

impl From<CoreAspectChoice> for core::AspectChoice {
    fn from(a: CoreAspectChoice) -> Self {
        match a {
            CoreAspectChoice::Auto => core::AspectChoice::Auto,
            CoreAspectChoice::Wide16x9 => core::AspectChoice::Wide16x9,
            CoreAspectChoice::Vertical9x16 => core::AspectChoice::Vertical9x16,
            CoreAspectChoice::Square => core::AspectChoice::Square,
            CoreAspectChoice::Classic4x3 => core::AspectChoice::Classic4x3,
            CoreAspectChoice::Portrait3x4 => core::AspectChoice::Portrait3x4,
            CoreAspectChoice::Portrait4x5 => core::AspectChoice::Portrait4x5,
        }
    }
}

/// Output width / height for a recording of `screen` size.
#[uniffi::export]
pub fn stage_aspect(screen: CoreSize, aspect: CoreAspectChoice, padding: f64) -> f64 {
    core::layout::stage_aspect(screen.into(), aspect.into(), padding)
}

/// Even output pixel size for a ratio and target height, at most 3840 × 2160.
#[uniffi::export]
pub fn output_size(ratio: f64, height: f64) -> CoreSize {
    let (w, h) = core::layout::output_size(ratio, height);
    CoreSize {
        w: w as f64,
        h: h as f64,
    }
}

/// The 12 layout numbers a camera layout settles to.
#[uniffi::export]
pub fn layout_target(
    layout: CoreCameraLayout,
    camera: CoreCameraStyle,
    has_camera: bool,
    aspect: f64,
    padding: f64,
    zoomed: bool,
) -> Vec<f64> {
    let state = core::layout::layout_target(
        layout.into(),
        &(&camera).into(),
        has_camera,
        aspect,
        padding,
        zoomed,
    );
    swift_numbers(&state, aspect)
}

/// The 12 numbers Swift reads for a layout state: as the core's, without the screen-cover
/// weight, and the camera's roundness as a fraction of its shorter side (the core keeps a
/// radius).
fn swift_numbers(s: &core::layout::LayoutState, aspect: f64) -> Vec<f64> {
    let mut a = s.to_array()[..12].to_vec();
    let shorter = (s.camera_rect.w * aspect).min(s.camera_rect.h);
    a[9] = if shorter > 0.0 { s.camera_roundness / shorter } else { 0.0 };
    a
}


/// The animated layout over source time: samples of 12 numbers each, flattened.
#[derive(uniffi::Record)]
pub struct CoreLayoutTrack {
    pub start: f64,
    pub rate: f64,
    pub values: Vec<f64>,
}

#[uniffi::export]
pub fn layout_track(
    project: CoreProject,
    padding: f64,
    duration: f64,
    has_camera: bool,
    aspect: f64,
    hidden: Vec<CoreRange>,
) -> CoreLayoutTrack {
    let project = core::Project::from(&project);
    let track = core::layout::layout_track(
        &project,
        padding,
        duration,
        has_camera,
        aspect,
        // The recording's own shape is not passed in; the output's stands in for it.
        aspect,
        None,
        &ranges_in(&hidden),
    );
    CoreLayoutTrack {
        start: track.start,
        rate: track.rate,
        values: track.samples.iter().flat_map(|s| swift_numbers(s, aspect)).collect(),
    }
}

/// Quiet stretches from per-window RMS levels.
#[uniffi::export]
pub fn silences(levels: Vec<f64>, window: f64, threshold: f64) -> Vec<CoreRange> {
    ranges_out(core::layout::silences(&levels, window, threshold))
}

/// When the camera hides during long silences.
#[uniffi::export]
pub fn hidden_ranges(silences: Vec<CoreRange>, minimum: f64) -> Vec<CoreRange> {
    ranges_out(core::layout::hidden_ranges(&ranges_in(&silences), minimum))
}

#[derive(uniffi::Record)]
pub struct CoreFaceSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
}

/// Face samples averaged over `window` seconds.
#[uniffi::export]
pub fn smooth_faces(samples: Vec<CoreFaceSample>, window: f64) -> Vec<CoreFaceSample> {
    let track = core::FaceTrack {
        samples: samples
            .iter()
            .map(|s| core::FaceSample {
                t: s.t,
                position: core::Point::new(s.x, s.y),
            })
            .collect(),
    };
    track
        .smoothed(window)
        .samples
        .iter()
        .map(|s| CoreFaceSample {
            t: s.t,
            x: s.position.x,
            y: s.position.y,
        })
        .collect()
}
