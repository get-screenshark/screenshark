//! Recording on Linux: the desktop's screen-cast portal decides what may be recorded, as it
//! does for the app. It asks the person at the computer the first time; the display chosen is
//! then remembered (its restore token, shared with the app), so agents record it with no
//! dialog from then on. Windows can't be listed or chosen by name: `pick: "window"` shows the
//! portal's window chooser.

use std::path::Path;

use screenshark_capture_linux::{AudioSource, RecordingOptions, SourceKind};
use screenshark_core::package::StyleConfig;
use screenshark_project::paths;
use screenshark_project::prefs::{self, SystemAudio};
use serde_json::{Value, json};

pub use screenshark_capture_linux::Recording;

/// The app's id: the portal remembers choices per app, so the recorder shares the app's.
const APP_ID: &str = "com.getscreenshark";

/// Tells the portals who's asking, before anything asks them for something.
pub fn init() {
    let _ = screenshark_capture_linux::portal::register_app(APP_ID);
}

/// The desktop doesn't let apps list displays or windows: says so, as the app does.
pub fn sources() -> Result<Value, String> {
    Ok(json!({
        "ok": true,
        "platform": "linux",
        "displays": [],
        "windows": [],
        "note": "On Linux the desktop's screen-sharing dialog chooses what's recorded. \
                 start_recording records the display chosen last (the dialog appears the \
                 first time); pick: \"window\" shows the window chooser.",
    }))
}

/// Gets a recording of what `params` asks for ready in `folder` (not started yet), and says
/// what it records. Waits for the desktop's dialog if it shows one.
pub fn prepare(params: &Value, folder: &Path) -> Result<(Recording, Value), String> {
    if params.get("window").is_some() || params.get("app").is_some() {
        return Err(
            "On Linux the desktop doesn't let apps choose a window themselves: record the \
             display (the default), or pass pick: \"window\" to show the window chooser to the \
             person at the computer"
                .into(),
        );
    }
    if params.get("area").is_some() {
        return Err(
            "Recording part of the screen isn't available to agents on Linux: record the \
             display, then crop it with set_style's crop"
                .into(),
        );
    }
    let token_file = paths::restore_token(false);
    let window = match params.get("pick").and_then(Value::as_str) {
        Some("window") => true,
        Some("display") => {
            // Forget the display chosen before, so the dialog asks.
            let _ = std::fs::remove_file(&token_file);
            false
        }
        Some(other) => return Err(format!("`pick` is display or window, not {other}")),
        None => false,
    };
    // Only a display choice is remembered: windows come and go.
    let restore_token = (!window)
        .then(|| std::fs::read_to_string(&token_file).ok())
        .flatten()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let asked = restore_token.is_none();

    let p = prefs::get();
    let options = RecordingOptions {
        restore_token,
        frame_rate: p.frame_rate,
        camera: p.camera.clone(),
        max_camera_height: p.max_camera_height,
        microphone: p
            .microphone
            .clone()
            .map(|id| AudioSource::Microphone((id != prefs::DEFAULT_MICROPHONE).then_some(id))),
        system_audio: match &p.system_audio {
            SystemAudio::None => None,
            SystemAudio::All => Some(AudioSource::System),
            SystemAudio::Apps(apps) => (!apps.is_empty())
                .then(|| AudioSource::Apps(apps.iter().map(|a| a.binary.clone()).collect())),
        },
        source: Some(if window {
            SourceKind::Window
        } else {
            SourceKind::Display
        }),
        area: None,
    };
    let recording = Recording::prepare(folder, &options).map_err(|e| e.to_string())?;
    if !window && let Some(token) = recording.restore_token() {
        let _ = token_file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(&token_file, token);
    }
    let meta = recording.current_metadata();
    let kind = if window { "window" } else { "display" };
    let what = json!({
        "kind": kind,
        "name": meta.source_name,
        "width": meta.screen_size.w,
        "height": meta.screen_size.h,
        "asked": asked,
    });
    Ok((recording, what))
}

/// Whether what's recorded went away (the desktop's "stop sharing", or the window closed).
pub fn source_ended(recording: &Recording) -> bool {
    recording.source_ended()
}

/// A new recording's style, as the app makes it; no second cursor where the desktop drew it
/// into the video.
pub fn style(recording: &Recording) -> StyleConfig {
    let mut style = prefs::style_for_new_recording();
    if recording.cursor_in_video() {
        style.cursor.is_visible = false;
    }
    style
}
