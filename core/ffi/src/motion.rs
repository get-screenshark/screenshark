//! Motion simulation.

use std::sync::Arc;

use screenshark_core as core;

use crate::types::*;

/// One simulated frame, in stage units.
#[derive(uniffi::Record)]
pub struct CoreFrame {
    pub screen_rect: CoreRect,
    pub background_rect: CoreRect,
    pub cursor_hotspot: CorePoint,
    pub cursor_scale: f64,
    pub cursor_rotation: f64,
    pub cursor_opacity: f64,
    pub cursor_blur: f64,
    pub cursor_id: i32,
    pub loupe_center: CorePoint,
    pub loupe_amount: f64,
    pub loupe_radius: f64,
    pub loupe_magnification: f64,
}

impl From<&core::Frame> for CoreFrame {
    fn from(f: &core::Frame) -> Self {
        CoreFrame {
            screen_rect: f.screen_rect.into(),
            background_rect: f.background_rect.into(),
            cursor_hotspot: f.cursor_hotspot.into(),
            cursor_scale: f.cursor_scale,
            cursor_rotation: f.cursor_rotation,
            cursor_opacity: f.cursor_opacity,
            cursor_blur: f.cursor_blur,
            cursor_id: f.cursor_id,
            loupe_center: f.loupe.center.into(),
            loupe_amount: f.loupe.amount,
            loupe_radius: f.loupe.radius,
            loupe_magnification: f.loupe.magnification,
        }
    }
}

/// Supplies the time-varying regions the motion simulation keeps to (source time in seconds).
#[uniffi::export(with_foreign)]
pub trait MotionEnvironment: Send + Sync {
    /// Stage region the screen may use, before padding.
    fn area_at(&self, source_time: f64) -> CoreRect;
    /// The camera overlay's stage rect, if one floats over the screen.
    fn camera_at(&self, source_time: f64) -> Option<CoreRect>;
}

/// Runs the motion simulation and returns every frame at 60 fps of output time.
#[uniffi::export]
pub fn simulate_motion(
    input: CoreInput,
    capture: CoreSize,
    project: CoreProject,
    stage: CoreSize,
    padding: f64,
    environment: Arc<dyn MotionEnvironment>,
) -> Vec<CoreFrame> {
    let raw = core::RawInput::from(&input);
    let project = core::Project::from(&project);
    let geometry = core::StageGeometry {
        size: stage.into(),
        padding,
    };
    let motion = core::Motion::simulate(
        &raw,
        capture.into(),
        &project,
        geometry,
        |s| (environment.area_at(s).into(), 0.0),
        |s| environment.camera_at(s).map(Into::into),
    );
    motion.frames.iter().map(CoreFrame::from).collect()
}

/// Index of the classic zoom that holds the screen at source time `s`, if any.
#[uniffi::export]
pub fn holding_zoom(s: f64, project: CoreProject) -> Option<u32> {
    core::holding_zoom(s, &core::Project::from(&project)).map(|i| i as u32)
}
