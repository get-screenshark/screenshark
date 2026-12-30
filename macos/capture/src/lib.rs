//! Recording on macOS: ScreenCaptureKit delivers a display, window or area without the cursor
//! (it's recorded on its own and redrawn by the editor), and the computer's sound and the
//! microphone; AVFoundation the camera; an event tap the clicks and keys; the Accessibility API
//! the text caret. The platform-independent `capture` crate turns it into a recording the
//! editor opens, laid out as the Swift app's were.

#![cfg(target_os = "macos")]

mod app_audio;
pub mod camera;
pub mod clock;
pub mod cursor;
pub mod devices;
pub mod focus;
pub mod input;
mod keys;
mod pcm;
pub mod permissions;
mod screen;
pub mod session;
pub mod sources;
pub mod track;

pub use camera::{CAMERA_FPS, CameraSession, CameraStream, CameraView};
pub use devices::{Device, cameras, default_microphone, microphones};
pub use input::InputMonitor;
pub use screenshark_capture::AudioWriter;
pub use session::{Recording, RecordingOptions, State, Target};
pub use sources::{Display, Window, displays, windows};
pub use track::Codec;

/// Why recording failed.
#[derive(Debug)]
pub enum CaptureError {
    /// The system's capture API refused or failed.
    Capture(String),
    /// Nothing was chosen to record (kept for parity with Linux).
    Cancelled,
    /// A stream failed.
    Stream(String),
    Io(String),
    /// No video frame was written.
    NothingRecorded,
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::Capture(e) => write!(f, "screen capture: {e}"),
            CaptureError::Cancelled => write!(f, "nothing was chosen to record"),
            CaptureError::Stream(e) => write!(f, "{e}"),
            CaptureError::Io(e) => write!(f, "{e}"),
            CaptureError::NothingRecorded => write!(f, "nothing was recorded"),
        }
    }
}

impl std::error::Error for CaptureError {}
