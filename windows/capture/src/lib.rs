//! Recording on Windows: Windows.Graphics.Capture delivers a display, window or area without
//! the cursor (it's recorded on its own and redrawn by the editor), WASAPI the microphone and
//! the computer's sound, Media Foundation the camera, and low-level hooks the clicks and keys.
//! The platform-independent `capture` crate turns it into a recording the editor opens like
//! one from the Mac.
//!
//! Unlike Wayland, Windows lets the app list displays and windows itself ([`sources`]), so
//! the app shows its own picker, and keep its own windows out of a capture
//! ([`sources::exclude_from_capture`]), so the recording controls can stay on screen.

#![cfg(windows)]

pub mod audio;
pub mod camera;
pub mod clipboard;
pub mod cursor;
pub mod focus;
pub mod input;
pub mod keys;
pub mod permissions;
pub mod playback;
pub mod qpc;
pub mod screen;
pub mod session;
pub mod shortcuts;
pub mod sources;

/// The video writer, shared with the other platforms (it lives in the `capture` crate).
pub use screenshark_capture::writer;

pub use audio::{AudioApp, AudioSource, AudioStream, Microphone, audio_apps, microphones};
pub use camera::{Camera, CameraStream, cameras};
pub use input::InputMonitor;
pub use screenshark_capture::AudioWriter;
pub use playback::AudioOutput;
pub use session::{Recording, RecordingOptions, State, Target};
pub use shortcuts::ShortcutSpec;
pub use sources::{Display, Window, displays, windows};

/// Why recording failed.
#[derive(Debug)]
pub enum CaptureError {
    /// The system's capture API refused or failed.
    Capture(String),
    /// The user closed the picker without choosing (kept for parity with Linux).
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
            CaptureError::NothingRecorded => write!(f, "no video frames were captured"),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<windows_core::Error> for CaptureError {
    fn from(e: windows_core::Error) -> Self {
        CaptureError::Capture(e.message())
    }
}

/// Makes this process per-monitor DPI aware (v2), so every API speaks physical pixels. The
/// app's windowing does this at launch; tools and tests call it themselves. Harmless when
/// already set.
pub fn ensure_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // SAFETY: no pointers; fails harmlessly if the awareness was set before.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Joins the multithreaded COM apartment on this thread (WinRT, WASAPI and Media Foundation
/// need COM). Harmless when already joined.
pub(crate) fn com_init() {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
    // SAFETY: no pointers; S_FALSE (already initialized) or RPC_E_CHANGED_MODE are fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Runs `f` on a thread of its own in the multithreaded COM apartment, so callers on any thread
/// (a UI thread, which needs the single-threaded one for drag and drop) can list devices.
pub(crate) fn on_mta<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| {
            com_init();
            f()
        })
        .join()
        .expect("device listing thread")
    })
}

/// A NUL-terminated UTF-16 string for Win32 calls.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A UTF-16 buffer up to its first NUL.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
