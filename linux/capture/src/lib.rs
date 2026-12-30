//! Recording on Linux: the desktop's screen-cast portal picks what to record, PipeWire
//! delivers the video with the cursor as metadata, and the platform-independent `capture`
//! crate turns it into a recording the editor opens like one from the Mac.

mod app_streams;
pub mod audio;
pub mod camera;
mod pw_camera;
pub mod input;
pub mod keyboard;
pub mod mutter;
pub mod permissions;
pub mod playback;
pub mod portal;
pub mod screen;
pub mod session;
pub mod shortcuts;
/// The video writer, shared with the other platforms (it lives in the `capture` crate).
pub use screenshark_capture::writer;

pub use audio::{AudioApp, AudioSource, AudioStream, Microphone, audio_apps, microphones};
pub use camera::{Camera, CameraStream, cameras};
pub use input::InputMonitor;
pub use mutter::{area_supported, snapshot};
pub use screenshark_capture::AudioWriter;
pub use playback::AudioOutput;
pub use portal::{ScreenCast, SourceKind};
pub use session::{Recording, RecordingOptions, State};
pub use shortcuts::ShortcutSpec;

/// Why recording failed.
#[derive(Debug)]
pub enum CaptureError {
    /// The screen-cast portal refused or failed.
    Portal(String),
    /// The user closed the picker without choosing.
    Cancelled,
    /// The PipeWire stream failed.
    Stream(String),
    Io(String),
    /// No video frame was written.
    NothingRecorded,
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaptureError::Portal(e) => write!(f, "screen sharing: {e}"),
            CaptureError::Cancelled => write!(f, "nothing was chosen to record"),
            CaptureError::Stream(e) => write!(f, "screen capture: {e}"),
            CaptureError::Io(e) => write!(f, "{e}"),
            CaptureError::NothingRecorded => write!(f, "no video frames were captured"),
        }
    }
}

impl std::error::Error for CaptureError {}
