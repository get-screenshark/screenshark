//! The recording toolbar's settings as they start, on every platform (the Mac, Linux and
//! Windows apps all read them through [`Prefs::default`](crate::prefs::Prefs)).

use crate::prefs::{AfterRecording, Source, SystemAudio};

/// What to record from.
pub const SOURCE: Source = Source::Display;
/// Highest camera resolution to record.
pub const MAX_CAMERA_HEIGHT: u32 = 1080;
/// Show the camera bubble while setting up.
pub const CAMERA_PREVIEW: bool = true;
/// What the computer plays, to record.
pub const SYSTEM_AUDIO: SystemAudio = SystemAudio::None;
/// Seconds of "get ready" before recording starts.
pub const COUNTDOWN: u32 = 3;
pub const FRAME_RATE: u32 = 60;
pub const AFTER_RECORDING: AfterRecording = AfterRecording::QuickExport;
/// Sounds when recording starts and stops.
pub const PLAY_SOUNDS: bool = true;
/// While recording: dim everything outside what's recorded.
pub const HIGHLIGHT_RECORDED_AREA: bool = true;
/// While recording: hide the desktop's icons.
pub const HIDE_DESKTOP_ICONS: bool = false;
/// While recording: hide the app's taskbar button or Dock icon.
pub const HIDE_APP_ICON: bool = true;
/// While recording: show the speaker notes.
pub const SPEAKER_NOTES: bool = false;
/// Make zooms from the clicks of each new recording.
pub const CREATE_ZOOMS: bool = true;
