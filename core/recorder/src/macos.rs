//! Recording on macOS: ScreenCaptureKit through `screenshark-capture-macos`. Screen Recording
//! permission belongs to whatever runs the command line (the terminal, or the agent's app):
//! macOS asks for it the first time.

use std::path::Path;

use screenshark_capture_macos::permissions::{self, Access};
use screenshark_capture_macos::{Display, RecordingOptions, Target, Window, default_microphone};
use screenshark_core::Rect;
use screenshark_core::package::StyleConfig;
use screenshark_project::prefs::{self, SystemAudio};
use serde_json::{Value, json};

pub use screenshark_capture_macos::Recording;

/// Nothing to set up on macOS.
pub fn init() {}

/// A new recording's style, as the Mac app makes it: the default style, with automatic zooms
/// if they're on.
pub fn style(_: &Recording) -> StyleConfig {
    let mut style = prefs::default_style();
    style.zoom.auto_zoom = prefs::get().create_zooms;
    style
}

const NO_PERMISSION: &str = "Can't see the screen: allow Screen Recording for this terminal (or the app running the agent) in System Settings → Privacy & Security, then restart it";

fn displays() -> Result<Vec<Display>, String> {
    screenshark_capture_macos::displays().map_err(|_| NO_PERMISSION.to_string())
}

fn windows() -> Result<Vec<Window>, String> {
    screenshark_capture_macos::windows().map_err(|_| NO_PERMISSION.to_string())
}

/// The main display: the one with the menu bar, whose top-left is the origin of global points.
fn is_main(d: &Display) -> bool {
    d.frame.x == 0.0 && d.frame.y == 0.0
}

fn rect_json(r: &Rect) -> Value {
    json!({ "x": r.x, "y": r.y, "width": r.w, "height": r.h })
}

/// The displays and windows there are to record, as the app lists them.
pub fn sources() -> Result<Value, String> {
    let displays: Vec<Value> = displays()?
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "main": is_main(d), "bounds": rect_json(&d.frame) }))
        .collect();
    let windows: Vec<Value> = windows()?
        .iter()
        .map(|w| json!({ "id": w.id, "app": w.app, "title": w.title, "bounds": rect_json(&w.frame) }))
        .collect();
    Ok(json!({ "ok": true, "displays": displays, "windows": windows }))
}

/// What to record, as the app takes it: `window` (an id), `app` (and `title`), else a
/// `display` (an id; the main one by default), with `area` (fractions of it) for part of it.
/// Also says what that is.
fn target(params: &Value) -> Result<(Target, Value), String> {
    let text = |k: &str| params.get(k).and_then(Value::as_str);
    let window_json = |w: &Window| json!({ "window": w.id, "app": w.app, "title": w.title });
    if let Some(id) = params.get("window").and_then(Value::as_u64) {
        let w = windows()?
            .into_iter()
            .find(|w| u64::from(w.id) == id)
            .ok_or_else(|| format!("No window {id} (list_sources shows them)"))?;
        return Ok((Target::Window(w.id), window_json(&w)));
    }
    if let Some(app) = text("app") {
        let app = app.to_lowercase();
        let title = text("title").map(str::to_lowercase);
        let w = windows()?
            .into_iter()
            .find(|w| {
                w.app.to_lowercase().contains(&app)
                    && title
                        .as_deref()
                        .is_none_or(|t| w.title.to_lowercase().contains(t))
            })
            .ok_or("No window of that app is open (list_sources shows them)")?;
        return Ok((Target::Window(w.id), window_json(&w)));
    }
    let all = displays()?;
    let display = match params.get("display").and_then(Value::as_u64) {
        Some(id) => all
            .iter()
            .find(|d| u64::from(d.id) == id)
            .ok_or_else(|| format!("No display {id} (list_sources shows them)"))?,
        None => all
            .iter()
            .find(|d| is_main(d))
            .or(all.first())
            .ok_or("No display found")?,
    };
    if let Some(area) = params.get("area") {
        let f = |k: &str| area.get(k).and_then(Value::as_f64);
        let (Some(x), Some(y), Some(w), Some(h)) = (f("x"), f("y"), f("width"), f("height")) else {
            return Err(
                "`area` needs x, y, width and height (fractions of the display, 0…1)".into(),
            );
        };
        let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        let (w, h) = (w.clamp(0.01, 1.0), h.clamp(0.01, 1.0));
        let b = display.frame;
        let rect = Rect::new(
            b.x + x * b.w,
            b.y + y * b.h,
            (w * b.w).max(32.0),
            (h * b.h).max(32.0),
        );
        return Ok((
            Target::Area {
                display: display.id,
                rect,
            },
            json!({ "display": display.id, "area": rect_json(&rect) }),
        ));
    }
    Ok((
        Target::Display(display.id),
        json!({ "display": display.id, "name": display.name }),
    ))
}

/// The recording's options: `target`, with the devices and settings chosen in the app. A
/// chosen microphone or camera that's turned off in System Settings is left out, as the app
/// leaves it out; also says which were.
fn options(target: Target) -> (RecordingOptions, Vec<&'static str>) {
    let p = prefs::get();
    let access = permissions::check_quick(true);
    let mut without = Vec::new();
    let mut options = RecordingOptions::new(target);
    options.frame_rate = p.frame_rate;
    options.camera = p.camera.clone();
    if options.camera.is_some() && access.camera == Access::Denied {
        options.camera = None;
        without.push("camera");
    }
    options.max_camera_height = p.max_camera_height;
    options.microphone = p.microphone.clone().and_then(|id| {
        if id == prefs::DEFAULT_MICROPHONE {
            default_microphone().map(|d| d.id)
        } else {
            Some(id)
        }
    });
    if options.microphone.is_some() && access.microphone == Access::Denied {
        options.microphone = None;
        without.push("microphone");
    }
    options.system_audio = !matches!(p.system_audio, SystemAudio::None);
    if let SystemAudio::Apps(apps) = &p.system_audio {
        options.system_audio_apps = Some(apps.iter().map(|a| a.binary.clone()).collect());
    }
    options.exclude_desktop_icons = p.hide_desktop_icons;
    (options, without)
}

/// Gets a recording of what `params` asks for ready in `folder` (not started yet), and says
/// what it records.
pub fn prepare(params: &Value, folder: &Path) -> Result<(Recording, Value), String> {
    let (target, mut what) = target(params)?;
    let (options, without) = options(target);
    let recording = Recording::prepare(folder, &options).map_err(|e| e.to_string())?;
    if !without.is_empty() {
        what["without"] = json!(without);
    }
    Ok((recording, what))
}

/// Whether what's recorded went away (the window closed).
pub fn source_ended(recording: &Recording) -> bool {
    recording.source_ended()
}
