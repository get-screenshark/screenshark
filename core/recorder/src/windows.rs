//! Recording on Windows: Windows.Graphics.Capture through `screenshark-capture-windows`.
//! Windows lets any app list and record displays and windows, so agents choose them as on the
//! Mac. Positions are physical pixels.

use std::path::Path;

use screenshark_capture_windows::audio::processes_of;
use screenshark_capture_windows::permissions::{self, Privacy};
use screenshark_capture_windows::sources::{self, Display, PixelRect, Window};
use screenshark_capture_windows::{AudioSource, CaptureError, RecordingOptions, Target};
use screenshark_core::package::RecordingMetadata;
use screenshark_core::package::StyleConfig;
use screenshark_project::paths;
use screenshark_project::prefs;
use serde_json::{Value, json};

/// A recording, and the desktop icons it hid (shown again however it ends).
pub struct Recording {
    inner: screenshark_capture_windows::Recording,
    _icons: Option<IconsHidden>,
}

impl Recording {
    pub fn start(&mut self) {
        self.inner.start();
    }

    pub fn pause(&mut self) {
        self.inner.pause();
    }

    pub fn resume(&mut self) {
        self.inner.resume();
    }

    pub fn cancel(self) {
        self.inner.cancel();
    }

    pub fn stop(self) -> Result<RecordingMetadata, CaptureError> {
        self.inner.stop()
    }
}

/// The desktop's icons, hidden while recording (the app's "Hide Desktop Icons"); shown again
/// when dropped.
struct IconsHidden;

impl IconsHidden {
    fn hide() -> Option<Self> {
        sources::desktop_icons_shown().then(|| {
            sources::set_desktop_icons(false);
            Self
        })
    }
}

impl Drop for IconsHidden {
    fn drop(&mut self) {
        sources::set_desktop_icons(true);
    }
}

/// Every API in physical pixels, as the app has them.
pub fn init() {
    screenshark_capture_windows::ensure_dpi_awareness();
}

fn rect_json(r: &PixelRect) -> Value {
    json!({ "x": r.x, "y": r.y, "width": r.width, "height": r.height })
}

/// The main display: the one at the desktop's origin.
fn main_display(displays: &[Display]) -> Option<&Display> {
    displays
        .iter()
        .find(|d| d.bounds.x == 0 && d.bounds.y == 0)
        .or_else(|| displays.first())
}

/// The displays and windows there are to record, as the app lists them.
pub fn sources() -> Result<Value, String> {
    let all = sources::displays();
    let main = main_display(&all).map(|d| d.id);
    let displays: Vec<Value> = all
        .iter()
        .map(|d| {
            json!({ "id": d.id, "name": d.name, "main": Some(d.id) == main,
                    "bounds": rect_json(&d.bounds) })
        })
        .collect();
    let windows: Vec<Value> = sources::windows()
        .iter()
        .map(|w| json!({ "id": w.id, "app": w.app, "title": w.title, "bounds": rect_json(&w.frame) }))
        .collect();
    Ok(json!({ "ok": true, "platform": "windows", "displays": displays, "windows": windows }))
}

/// What to record, as the app takes it: `window` (an id), `app` (and `title`), else a
/// `display` (an id; the main one by default), with `area` (fractions of it) for part of it.
/// Also says what that is.
fn target(params: &Value) -> Result<(Target, Value), String> {
    let text = |k: &str| params.get(k).and_then(Value::as_str);
    let window_json = |w: &Window| json!({ "window": w.id, "app": w.app, "title": w.title });
    if let Some(id) = params.get("window").and_then(Value::as_i64) {
        let w = sources::windows()
            .into_iter()
            .find(|w| w.id as i64 == id)
            .ok_or_else(|| format!("No window {id} (list_sources shows them)"))?;
        return Ok((Target::Window(w.id), window_json(&w)));
    }
    if let Some(app) = text("app") {
        let app = app.to_lowercase();
        let title = text("title").map(str::to_lowercase);
        let w = sources::windows()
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
    let all = sources::displays();
    let display = match params.get("display").and_then(Value::as_i64) {
        Some(id) => all
            .iter()
            .find(|d| d.id as i64 == id)
            .ok_or_else(|| format!("No display {id} (list_sources shows them)"))?,
        None => main_display(&all).ok_or("No display found")?,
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
        let b = display.bounds;
        let (bw, bh) = (f64::from(b.width), f64::from(b.height));
        let rect = PixelRect {
            x: b.x + (x * bw).round() as i32,
            y: b.y + (y * bh).round() as i32,
            width: ((w * bw).round() as i32).max(32),
            height: ((h * bh).round() as i32).max(32),
        };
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

/// The computer's sound as the Windows app records it: its own setting (in `windows.json`,
/// apps kept by their program file), not the shared one.
fn system_audio() -> Option<AudioSource> {
    let saved = windows_prefs()?;
    match saved.get("system_audio")? {
        Value::String(mode) if mode == "All" => Some(AudioSource::System),
        Value::Object(mode) => {
            let pids: Vec<u32> = mode
                .get("Apps")?
                .as_array()?
                .iter()
                .filter_map(|a| a.get("exe")?.as_str())
                .flat_map(|exe| processes_of(Path::new(exe)))
                .collect();
            (!pids.is_empty()).then_some(AudioSource::Apps(pids))
        }
        _ => None,
    }
}

/// The recording's options: `target`, with the devices and settings chosen in the app. A
/// chosen microphone or camera that's turned off for desktop apps is left out (the app asks
/// first; there's no one to ask here); also says which were.
fn options(target: Target) -> (RecordingOptions, Vec<&'static str>) {
    let p = prefs::get();
    let mut without = Vec::new();
    let mut allowed = |chosen: bool, privacy: Privacy, name: &'static str| {
        let ok = !chosen || permissions::allowed(privacy);
        if !ok {
            without.push(name);
        }
        ok
    };
    let camera = allowed(p.camera.is_some(), Privacy::Camera, "camera");
    let microphone = allowed(p.microphone.is_some(), Privacy::Microphone, "microphone");
    let options = RecordingOptions {
        target,
        frame_rate: p.frame_rate,
        camera: p.camera.clone().filter(|_| camera),
        max_camera_height: p.max_camera_height,
        microphone: p
            .microphone
            .clone()
            .filter(|_| microphone)
            .map(|id| AudioSource::Microphone((id != prefs::DEFAULT_MICROPHONE).then_some(id))),
        system_audio: system_audio(),
    };
    (options, without)
}

/// The Windows app's own settings (`windows.json`), beside the shared ones.
fn windows_prefs() -> Option<Value> {
    std::fs::read(paths::config_dir().join("windows.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Gets a recording of what `params` asks for ready in `folder` (not started yet), and says
/// what it records.
pub fn prepare(params: &Value, folder: &Path) -> Result<(Recording, Value), String> {
    let (target, mut what) = target(params)?;
    let (options, without) = options(target);
    let hide_icons = windows_prefs()
        .and_then(|w| w.get("hide_desktop_icons")?.as_bool())
        .unwrap_or(false);
    // Hidden before the capture starts, so its first frames don't show them.
    let icons = hide_icons.then(IconsHidden::hide).flatten();
    let inner = screenshark_capture_windows::Recording::prepare(folder, &options)
        .map_err(|e| e.to_string())?;
    if !without.is_empty() {
        what["without"] = json!(without);
    }
    Ok((
        Recording {
            inner,
            _icons: icons,
        },
        what,
    ))
}

/// Whether what's recorded went away (the window closed).
pub fn source_ended(recording: &Recording) -> bool {
    recording.inner.source_ended()
}

/// A new recording's style, as the app makes it.
pub fn style(_: &Recording) -> StyleConfig {
    prefs::style_for_new_recording()
}
