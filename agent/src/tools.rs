//! The tools: what an agent can do, each with a JSON schema for its arguments. The command
//! line and the MCP server both run them.
//!
//! Times are **output seconds** (the edited video: what frames, exports and `inspect_project`
//! show) unless a name says `source`. Positions are fractions 0…1, top-left origin.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use screenshark_core::editor::{Item, TrackKind};
use screenshark_core::geometry::{Point, Rect};
use screenshark_core::model::{Color, MaskKind, Presentation, ZoomMode};
use screenshark_core::package::Project;
use screenshark_project::prefs::{self, ExportPrefs, Format, Quality};
use screenshark_project::{export, frames as preview, paths, share};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::project::{self, Opened, round};

/// What a tool gives back: JSON, and images (shown to MCP agents, saved to files either way).
pub struct Reply {
    pub json: Value,
    pub images: Vec<Image>,
}

pub struct Image {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

impl From<Value> for Reply {
    fn from(json: Value) -> Self {
        Reply {
            json,
            images: Vec::new(),
        }
    }
}

/// Reports progress of long tools (exports, transcription): a step and 0…1.
pub type Progress<'a> = &'a mut dyn FnMut(&str, f32);

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// The arguments' properties (JSON Schema), and which are required.
    pub properties: fn() -> Value,
    pub required: &'static [&'static str],
    pub run: fn(&Value, Progress) -> Result<Reply, String>,
}

impl Tool {
    pub fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": (self.properties)(),
            "required": self.required,
        })
    }
}

pub fn find(name: &str) -> Option<&'static Tool> {
    let name = name.replace('-', "_");
    TOOLS.iter().find(|t| t.name == name)
}

fn project_prop() -> Value {
    json!({
        "type": "string",
        "description": "The project: a path to its .studiorec folder, or its name (or part of it). Omit for the newest recording."
    })
}

/// Properties with `project` added.
fn with_project(mut props: Value) -> Value {
    if let Some(map) = props.as_object_mut() {
        map.insert("project".into(), project_prop());
    }
    props
}

fn num(description: &str) -> Value {
    json!({ "type": "number", "description": description })
}

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

pub static TOOLS: &[Tool] = &[
    // ---------------------------------------------------------------------------------------
    // Recording (through the app, which opens if need be)
    Tool {
        name: "list_sources",
        description: "What can be recorded: the displays and the open windows (with ids, app names, titles and positions).",
        properties: || json!({}),
        required: &[],
        run: list_sources,
    },
    Tool {
        name: "start_recording",
        description: "Start recording the screen: a display (the main one by default), part of it, or one app's window. Returns once it's recording. Then do what should be recorded, and call stop_recording. For a browser, first close its automation banner (\"started debugging this browser\" / \"controlled by automated software\") and bring the tab you will drive to the front. For a single browser tab, default to area = just the page content (no address bar, tabs or toolbar); include the address bar only if the user asks. Pause while you think or wait; resume right before acting.",
        properties: || {
            json!({
                "display": num("A display id (list_sources)."),
                "window": num("A window id (list_sources)."),
                "app": string("Record this app's front window (part of its name, like \"Chrome\")."),
                "title": string("With app: the window whose title contains this."),
                "area": { "type": "object", "description": "Part of the display: {x, y, width, height} as fractions 0…1.",
                          "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "width": { "type": "number" }, "height": { "type": "number" } } },
                "countdown": num("Seconds of countdown first (default 0)."),
            })
        },
        required: &[],
        run: start_recording,
    },
    Tool {
        name: "stop_recording",
        description: "Stop recording and save it as a project. Returns the project's path, ready for the editing tools.",
        properties: || json!({}),
        required: &[],
        run: stop_recording,
    },
    Tool {
        name: "pause_recording",
        description: "Pause the recording (resume_recording carries on). Pause whenever you are thinking, planning or doing nothing on screen, and while closing a browser's automation banner, so the video has no dead time.",
        properties: || json!({}),
        required: &[],
        run: |_, _| crate::app::request("pause_recording", json!({})).map(Reply::from),
    },
    Tool {
        name: "resume_recording",
        description: "Resume a paused recording.",
        properties: || json!({}),
        required: &[],
        run: |_, _| crate::app::request("resume_recording", json!({})).map(Reply::from),
    },
    Tool {
        name: "cancel_recording",
        description: "Stop recording and throw it away.",
        properties: || json!({}),
        required: &[],
        run: |_, _| crate::app::request("cancel_recording", json!({})).map(Reply::from),
    },
    Tool {
        name: "recording_status",
        description: "Whether the app is recording (or getting ready, or paused).",
        properties: || json!({}),
        required: &[],
        run: |_, _| crate::app::request("status", json!({})).map(Reply::from),
    },
    // ---------------------------------------------------------------------------------------
    // Projects
    Tool {
        name: "list_projects",
        description: "List ScreenShark recordings (projects), newest first, with their names, paths and lengths.",
        properties: || json!({ "limit": num("At most this many (default 20).") }),
        required: &[],
        run: list_projects,
    },
    Tool {
        name: "inspect_project",
        description: "Everything about a project: its length, clips (cuts and speed), zooms, text, masks, transcript state, style, and what happened in the recording (clicks with times and positions, typing). Start here before editing. All times are output seconds of the edited video.",
        properties: || with_project(json!({})),
        required: &[],
        run: inspect_project,
    },
    Tool {
        name: "get_project",
        description: "The project's raw project.json (times in it are SOURCE seconds of the recording, not output seconds). Use with update_project for edits no other tool covers.",
        properties: || with_project(json!({})),
        required: &[],
        run: get_project,
    },
    Tool {
        name: "update_project",
        description: "Merge a JSON patch into project.json (RFC 7396 merge patch: objects merge, null deletes, arrays replace). Times in project.json are SOURCE seconds. Validated before saving.",
        properties: || {
            with_project(
                json!({ "patch": { "type": "object", "description": "The merge patch." } }),
            )
        },
        required: &["patch"],
        run: update_project,
    },
    Tool {
        name: "set_style",
        description: "Change the look: merge a JSON patch into the project's style (background, padding, cornerRadius, shadow, aspect, cursor, zoom, camera, captions, keystrokes, audio…). get_project or inspect_project shows the current style and its field names. aspect is one of auto, wide16x9, vertical9x16, square, classic4x3, portrait3x4, portrait4x5. For the background use set_background. Examples: {\"padding\":0.1}, {\"aspect\":\"wide16x9\"}, {\"cursor\":{\"size\":64}}, {\"captions\":{\"isVisible\":true}}.",
        properties: || {
            with_project(
                json!({ "patch": { "type": "object", "description": "Merge patch for the style." } }),
            )
        },
        required: &["patch"],
        run: set_style,
    },
    Tool {
        name: "set_background",
        description: "Set what's behind the screen: a built-in wallpaper, a colour, a gradient, an image file, or the desktop picture. Give one of them.",
        properties: || {
            with_project(json!({
                "wallpaper": { "type": "string", "enum": wallpapers(), "description": "A built-in wallpaper." },
                "color": string("A hex colour, like #1E293B."),
                "gradient": { "type": "array", "items": { "type": "string" }, "description": "Two or more hex colours, top-left to bottom-right." },
                "image": string("An image file's path."),
                "desktop": boolean("This computer's desktop picture."),
                "blur": num("Blur the background, 0…1."),
            }))
        },
        required: &[],
        run: set_background,
    },
    Tool {
        name: "undo",
        description: "Undo the last change a tool saved to the project (repeatable).",
        properties: || with_project(json!({})),
        required: &[],
        run: undo,
    },
    // ---------------------------------------------------------------------------------------
    // Seeing it
    Tool {
        name: "render_frame",
        description: "Render one frame of the edited video at a time, as a PNG (shown to you, and saved). Use it to check an edit.",
        properties: || {
            with_project(json!({
                "time": num("Output seconds (default 0)."),
                "out": string("Where to save the PNG (default: a temporary file)."),
            }))
        },
        required: &[],
        run: render_frame,
    },
    Tool {
        name: "contact_sheet",
        description: "Render evenly spaced frames of the edited video as one grid image (JPEG), to see the whole video at a glance. Returns each tile's time.",
        properties: || {
            with_project(json!({
                "start": num("Output seconds (default 0)."),
                "end": num("Output seconds (default: the end)."),
                "count": num("How many frames (default 12, at most 48)."),
                "columns": num("Frames per row (default 4)."),
                "out": string("Where to save the JPEG (default: a temporary file)."),
            }))
        },
        required: &[],
        run: contact_sheet,
    },
    // ---------------------------------------------------------------------------------------
    // Speech
    Tool {
        name: "transcribe",
        description: "Recognize the recording's speech (on this computer; downloads the speech model the first time). Makes the transcript that captions, get_transcript, delete_words, remove_filler_words and tighten_pauses use. Can take a while.",
        properties: || with_project(json!({})),
        required: &[],
        run: transcribe,
    },
    Tool {
        name: "get_transcript",
        description: "The transcript: every word with its id and output time (null when cut), and whether it's deleted (cut from the video) or hidden (left out of captions).",
        properties: || with_project(json!({})),
        required: &[],
        run: get_transcript,
    },
    Tool {
        name: "delete_words",
        description: "Cut words from the video by their ids (from get_transcript): their part of the video goes.",
        properties: || {
            with_project(
                json!({ "ids": { "type": "array", "items": { "type": "string" }, "description": "Word ids." } }),
            )
        },
        required: &["ids"],
        run: delete_words,
    },
    Tool {
        name: "remove_filler_words",
        description: "Cut filler words (um, uh, …) from the video. Needs a transcript.",
        properties: || with_project(json!({})),
        required: &[],
        run: remove_filler_words,
    },
    Tool {
        name: "tighten_pauses",
        description: "Shorten long silences between words. Needs a transcript.",
        properties: || with_project(json!({})),
        required: &[],
        run: tighten_pauses,
    },
    // ---------------------------------------------------------------------------------------
    // Cutting
    Tool {
        name: "cut",
        description: "Remove a stretch of the video, start to end (output seconds).",
        properties: || {
            with_project(json!({ "start": num("Output seconds."), "end": num("Output seconds.") }))
        },
        required: &["start", "end"],
        run: cut,
    },
    Tool {
        name: "trim",
        description: "Keep only start to end (output seconds): everything before and after goes.",
        properties: || {
            with_project(
                json!({ "start": num("Output seconds (default 0)."), "end": num("Output seconds (default: the end).") }),
            )
        },
        required: &[],
        run: trim,
    },
    Tool {
        name: "set_speed",
        description: "Play start to end (output seconds) at a speed: 2 is twice as fast, 0.5 half. Omit start and end for the whole video.",
        properties: || {
            with_project(
                json!({ "start": num("Output seconds."), "end": num("Output seconds."), "speed": num("0.25 to 16.") }),
            )
        },
        required: &["speed"],
        run: set_speed,
    },
    Tool {
        name: "speed_up_typing",
        description: "Speed up every stretch of typing in the recording.",
        properties: || with_project(json!({ "speed": num("Speed (default 3).") })),
        required: &[],
        run: speed_up_typing,
    },
    Tool {
        name: "reset_cuts",
        description: "Undo every cut and speed change: the whole recording, at normal speed.",
        properties: || with_project(json!({})),
        required: &[],
        run: reset_cuts,
    },
    // ---------------------------------------------------------------------------------------
    // Zooms, text, masks
    Tool {
        name: "auto_zoom",
        description: "Replace the automatic zooms with new ones around the recording's clicks (the zooms you added stay).",
        properties: || with_project(json!({})),
        required: &[],
        run: auto_zoom,
    },
    Tool {
        name: "add_zoom",
        description: "Zoom in from start to end (output seconds). Give x and y (0…1 of the screen) to zoom on that point, or leave them out to follow the cursor.",
        properties: || {
            with_project(json!({
                "start": num("Output seconds."),
                "end": num("Output seconds."),
                "scale": num("How far in: 1.25 to 4 (default 2)."),
                "x": num("Point to zoom on, 0…1 from the left."),
                "y": num("Point to zoom on, 0…1 from the top."),
                "loupe": boolean("A round magnifier instead of zooming the whole screen."),
                "instant": boolean("Snap in and out instead of animating."),
            }))
        },
        required: &["start", "end"],
        run: add_zoom,
    },
    Tool {
        name: "add_text",
        description: "Show text over the video from start to end (output seconds).",
        properties: || {
            with_project(json!({
                "start": num("Output seconds."),
                "end": num("Output seconds."),
                "text": string("The text."),
                "x": num("Centre, 0…1 from the left (default 0.5)."),
                "y": num("Centre, 0…1 from the top (default 0.12)."),
                "size": num("Height as a fraction of the video's (default 0.06)."),
                "color": string("Hex colour (default #FFFFFF)."),
                "background": boolean("A dark box behind it (default true)."),
            }))
        },
        required: &["start", "end", "text"],
        run: add_text,
    },
    Tool {
        name: "add_mask",
        description: "Blur part of the screen (to hide something private), or highlight it (dim everything else), from start to end (output seconds). The area is x, y, width, height as fractions of the screen.",
        properties: || {
            with_project(json!({
                "start": num("Output seconds."),
                "end": num("Output seconds."),
                "kind": { "type": "string", "enum": ["blur", "highlight"], "description": "Default blur." },
                "x": num("Left edge, 0…1."),
                "y": num("Top edge, 0…1."),
                "width": num("0…1."),
                "height": num("0…1."),
            }))
        },
        required: &["start", "end", "x", "y", "width", "height"],
        run: add_mask,
    },
    Tool {
        name: "remove_items",
        description: "Remove zooms, text, masks, captions or clips by id (ids from inspect_project), or every item of a kind.",
        properties: || {
            with_project(json!({
                "ids": { "type": "array", "items": { "type": "string" }, "description": "Item ids." },
                "all": { "type": "string", "enum": ["zooms", "texts", "masks", "captions", "layouts"], "description": "Remove every item of this kind instead." },
            }))
        },
        required: &[],
        run: remove_items,
    },
    // ---------------------------------------------------------------------------------------
    // Output
    Tool {
        name: "export",
        description: "Export the edited video as an MP4 or GIF file. Returns the file's path.",
        properties: || {
            with_project(json!({
                "format": { "type": "string", "enum": ["mp4", "gif"], "description": "Default mp4." },
                "resolution": num("Height in pixels: 480, 720, 1080, 1440 or 2160 (default 1080; GIF 480)."),
                "fps": num("Frames per second: 24, 30 or 60 (default 60; GIF 15)."),
                "quality": { "type": "string", "enum": ["studio", "social", "web", "web_low"], "description": "Default social." },
                "captions": boolean("Also write the captions as an .srt file."),
                "out": string("The file to write (default: the exports folder)."),
            }))
        },
        required: &[],
        run: export_video,
    },
    Tool {
        name: "share",
        description: "Upload the edited video and get a public link anyone can watch (needs signing in: `screenshark login` once, or the app signed in). Returns the link.",
        properties: || {
            with_project(
                json!({ "title": string("The video's title (default: the project's name).") }),
            )
        },
        required: &[],
        run: share_video,
    },
];

// -------------------------------------------------------------------------------------------
// Argument helpers

fn f(args: &Value, key: &str) -> Option<f64> {
    match args.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn need_f(args: &Value, key: &str) -> Result<f64, String> {
    f(args, key).ok_or_else(|| format!("`{key}` is required (a number)"))
}

fn s<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn flag(args: &Value, key: &str) -> Option<bool> {
    match args.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn ids(args: &Value) -> Result<BTreeSet<Uuid>, String> {
    let list: Vec<String> = match args.get("ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        Some(Value::String(s)) => s.split(',').map(|s| s.trim().to_string()).collect(),
        _ => return Err("`ids` must be a list of ids".into()),
    };
    list.iter()
        .filter(|s| !s.is_empty())
        .map(|s| Uuid::parse_str(s).map_err(|_| format!("Not an id: {s}")))
        .collect()
}

/// An output range from `start`/`end` (defaults: the whole video), as source times.
fn source_range(p: &Opened, args: &Value, required: bool) -> Result<(f64, f64), String> {
    let (start, end) = if required {
        (need_f(args, "start")?, need_f(args, "end")?)
    } else {
        (
            f(args, "start").unwrap_or(0.0),
            f(args, "end").unwrap_or_else(|| p.duration()),
        )
    };
    if end <= start {
        return Err("`end` must be after `start`".into());
    }
    let duration = p.duration();
    if start >= duration {
        return Err(format!("The video is {:.2} s long", duration));
    }
    Ok((p.source(start), p.source(end.min(duration))))
}

fn hex(color: &str) -> Result<Color, String> {
    let h = color.trim().trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).map_err(|_| format!("Not a hex colour: {color}"))?;
    let (rgb, a) = match h.len() {
        6 => (v, 255),
        8 => (v >> 8, v & 0xFF),
        _ => return Err(format!("Not a hex colour: {color}")),
    };
    let c = |shift: u32| f64::from((rgb >> shift) & 0xFF) / 255.0;
    Ok(Color {
        r: c(16),
        g: c(8),
        b: c(0),
        a: f64::from(a) / 255.0,
    })
}

fn temp_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("screenshark-agent");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

/// After an edit: saves, and says what the video is now.
fn saved(p: &mut Opened, extra: Value) -> Result<Reply, String> {
    if let Some(status) = p.engine.status.take() {
        if !p.engine.has_unsaved_changes {
            return Err(status);
        }
    }
    p.save()?;
    let mut reply = json!({ "ok": true, "duration": round(p.duration()) });
    if let (Some(map), Value::Object(extra)) = (reply.as_object_mut(), extra) {
        map.extend(extra);
    }
    Ok(reply.into())
}

// -------------------------------------------------------------------------------------------
// Recording

fn list_sources(_: &Value, _: Progress) -> Result<Reply, String> {
    let mut answer = crate::app::request("list_sources", json!({}))?;
    if let Some(map) = answer.as_object_mut() {
        map.remove("ok");
    }
    Ok(answer.into())
}

fn start_recording(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut params = args.clone();
    if params.get("countdown").is_none() {
        params["countdown"] = json!(0);
    }
    let started = crate::app::request("start_recording", params)?;
    // Getting ready (and any countdown): back once it's recording.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let status = crate::app::request("status", json!({}))?;
        if status["recording"] == json!(true) {
            return Ok(json!({ "ok": true, "recording": started["recording"] }).into());
        }
        if status["active"] != json!(true) {
            return Err(
                "The recording didn't start (ScreenShark may need permission: check its window)"
                    .into(),
            );
        }
        if std::time::Instant::now() > until {
            return Err("The recording is taking too long to start".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

fn stop_recording(_: &Value, _: Progress) -> Result<Reply, String> {
    let answer = crate::app::request("stop_recording", json!({}))?;
    let path = answer["project"].as_str().ok_or("No project came back")?;
    let p = project::open_path(Path::new(path))?;
    Ok(json!({ "ok": true, "project": path, "name": p.package.name(), "duration": round(p.duration()),
               "next": "inspect_project, then edit; render_frame or contact_sheet to check" }).into())
}

// -------------------------------------------------------------------------------------------
// Projects

fn list_projects(args: &Value, _: Progress) -> Result<Reply, String> {
    let limit = f(args, "limit").map_or(20, |n| n.max(1.0) as usize);
    let projects: Vec<Value> = project::all()
        .into_iter()
        .take(limit)
        .filter_map(|package| {
            let opened = project::open_path(&package.path).ok()?;
            Some(json!({
                "name": package.name(),
                "path": package.path,
                "created": opened.engine.project().created_at,
                "duration": round(opened.duration()),
                "source": opened.meta.source_name,
            }))
        })
        .collect();
    Ok(json!({ "folder": paths::projects(), "projects": projects }).into())
}

fn inspect_project(args: &Value, _: Progress) -> Result<Reply, String> {
    let p = project::open(args)?;
    let project = p.engine.project();
    let meta = &p.meta;
    let w = meta.capture_rect.w.max(1.0);
    let h = meta.capture_rect.h.max(1.0);
    let range = |start: f64, end: f64| (p.nearest_output(start), p.nearest_output(end));

    let clips: Vec<Value> = project
        .clips
        .iter()
        .map(|c| {
            json!({
                "id": c.id,
                "sourceStart": round(c.start),
                "sourceEnd": round(c.end),
                "speed": c.speed,
                "start": p.nearest_output(c.start),
                "end": p.nearest_output(c.end),
            })
        })
        .collect();
    let zooms: Vec<Value> = project
        .zooms
        .iter()
        .map(|z| {
            let (start, end) = range(z.start, z.end);
            let target = match z.mode {
                ZoomMode::FollowCursor => json!("cursor"),
                ZoomMode::Manual(pt) => json!({ "x": round(pt.x), "y": round(pt.y) }),
            };
            json!({
                "id": z.id, "start": start, "end": end, "scale": z.scale, "target": target,
                "loupe": z.presentation == Presentation::Loupe, "auto": z.is_auto,
                "enabled": z.is_enabled,
            })
        })
        .collect();
    let texts: Vec<Value> = project
        .texts
        .iter()
        .map(|t| {
            let (start, end) = range(t.start, t.end);
            json!({ "id": t.id, "start": start, "end": end, "text": t.text,
                    "x": t.position.x, "y": t.position.y, "size": t.size })
        })
        .collect();
    let masks: Vec<Value> = project
        .masks
        .iter()
        .map(|m| {
            let (start, end) = range(m.start, m.end);
            json!({ "id": m.id, "start": start, "end": end, "kind": m.kind,
                    "x": m.rect.x, "y": m.rect.y, "width": m.rect.w, "height": m.rect.h })
        })
        .collect();
    let clicks: Vec<Value> = p
        .events
        .clicks
        .iter()
        .take(300)
        .map(|c| {
            json!({ "time": p.output(c.t), "x": round(c.x / w), "y": round(c.y / h),
                    "button": c.button })
        })
        .collect();
    let typing: Vec<Value> = p
        .engine
        .typing_runs(&p.events)
        .iter()
        .map(|(r, _)| json!({ "start": p.nearest_output(r.lo), "end": p.nearest_output(r.hi) }))
        .collect();
    let file = |f: Option<&str>| p.package.file(f).is_some_and(|f| f.exists());
    let deleted = project.transcript.iter().filter(|w| w.is_deleted).count();
    Ok(json!({
        "name": p.package.name(),
        "path": p.package.path,
        "duration": round(p.duration()),
        "recording": {
            "duration": round(meta.duration),
            "source": meta.source_name,
            "width": (meta.capture_rect.w * meta.point_scale).round(),
            "height": (meta.capture_rect.h * meta.point_scale).round(),
            "fps": meta.frame_rate,
            "camera": file(meta.camera_file.as_deref()),
            "microphone": file(meta.microphone_file.as_deref()),
            "systemAudio": file(meta.system_audio_file.as_deref()),
        },
        "clips": clips,
        "zooms": zooms,
        "texts": texts,
        "masks": masks,
        "captions": project.captions.len(),
        "transcript": {
            "words": project.transcript.len(),
            "deleted": deleted,
            "hint": if project.transcript.is_empty() { "No transcript yet: run transcribe." } else { "get_transcript lists the words." },
        },
        "activity": { "clicks": clicks, "typing": typing },
        "style": project.style,
        "notes": "Times are output seconds of the edited video (null: that moment is cut). Positions are 0…1 of the screen, top-left origin.",
    })
    .into())
}

fn get_project(args: &Value, _: Progress) -> Result<Reply, String> {
    let p = project::open(args)?;
    Ok(json!({ "path": p.package.path, "project": p.engine.project() }).into())
}

/// RFC 7396.
fn merge(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(patch) => {
            if !target.is_object() {
                *target = Value::Object(Map::new());
            }
            let map = target.as_object_mut().expect("an object");
            for (k, v) in patch {
                if v.is_null() {
                    map.remove(k);
                } else {
                    merge(map.entry(k.clone()).or_insert(Value::Null), v);
                }
            }
        }
        other => *target = other.clone(),
    }
}

fn patched(project: &Project, at: Option<&str>, patch: &Value) -> Result<Project, String> {
    if !patch.is_object() {
        return Err("`patch` must be a JSON object".into());
    }
    let mut value = serde_json::to_value(project).map_err(|e| e.to_string())?;
    let target = match at {
        Some(key) => value.get_mut(key).ok_or("no such field")?,
        None => &mut value,
    };
    merge(target, patch);
    let next: Project = serde_json::from_value(value)
        .map_err(|e| format!("That patch doesn't fit the project: {e}"))?;
    // The project reads leniently (a value it doesn't understand becomes the default): say
    // which values didn't take, instead of saving the defaults.
    let mut written = serde_json::to_value(&next).map_err(|e| e.to_string())?;
    if let Some(key) = at {
        written = written.get(key).cloned().unwrap_or(Value::Null);
    }
    let mut rejected = Vec::new();
    unmatched(patch, &written, String::new(), &mut rejected);
    if !rejected.is_empty() {
        return Err(format!(
            "These values weren't accepted (unknown field, or the wrong kind of value): {}. \
             get_project shows the fields and their current values.",
            rejected.join(", ")
        ));
    }
    Ok(next)
}

/// The patch's values (leaves) that aren't in `written` as given.
fn unmatched(patch: &Value, written: &Value, path: String, out: &mut Vec<String>) {
    match patch {
        Value::Object(map) => {
            for (k, v) in map {
                let here = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match written.get(k) {
                    _ if v.is_null() => {}
                    Some(w) => unmatched(v, w, here, out),
                    None => out.push(format!("{here} = {v}")),
                }
            }
        }
        Value::Number(n) => {
            let same = written
                .as_f64()
                .zip(n.as_f64())
                .is_some_and(|(a, b)| (a - b).abs() < 1e-9);
            if !same {
                out.push(format!("{path} = {patch}"));
            }
        }
        _ => {
            if patch != written {
                out.push(format!("{path} = {patch}"));
            }
        }
    }
}

fn patch_arg(args: &Value) -> Result<Value, String> {
    match args.get("patch") {
        Some(Value::String(s)) => serde_json::from_str(s).map_err(|e| format!("`patch`: {e}")),
        Some(v) => Ok(v.clone()),
        None => Err("`patch` is required".into()),
    }
}

fn update_project(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let next = patched(p.engine.project(), None, &patch_arg(args)?)?;
    p.engine.edit("Update", false, |project| *project = next);
    saved(&mut p, json!({}))
}

fn set_style(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let next = patched(p.engine.project(), Some("style"), &patch_arg(args)?)?;
    p.engine.edit("Style", false, |project| *project = next);
    let style = p.engine.project().style.clone();
    saved(&mut p, json!({ "style": style }))
}

fn wallpapers() -> Vec<&'static str> {
    screenshark_raster::background::WALLPAPERS
        .iter()
        .map(|w| w.name)
        .collect()
}

fn set_background(args: &Value, _: Progress) -> Result<Reply, String> {
    use screenshark_core::package::style::Background;
    let mut p = project::open(args)?;
    let background = if let Some(name) = s(args, "wallpaper") {
        let name = wallpapers()
            .into_iter()
            .find(|w| w.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                format!(
                    "No wallpaper {name}; there are: {}",
                    wallpapers().join(", ")
                )
            })?;
        Some(Background::Wallpaper(name.into()))
    } else if let Some(c) = s(args, "color") {
        Some(Background::Color(hex(c)?))
    } else if let Some(list) = args.get("gradient") {
        let colors: Vec<Color> = match list {
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(hex)
                .collect::<Result<_, _>>()?,
            Value::String(s) => s.split(',').map(hex).collect::<Result<_, _>>()?,
            _ => return Err("`gradient` is a list of hex colours".into()),
        };
        if colors.len() < 2 {
            return Err("A gradient needs two colours or more".into());
        }
        Some(Background::Gradient {
            colors,
            angle: 45.0,
        })
    } else if let Some(image) = s(args, "image") {
        let path = std::fs::canonicalize(image).map_err(|_| format!("No image at {image}"))?;
        Some(Background::Image {
            path: path.to_string_lossy().into_owned(),
        })
    } else if flag(args, "desktop") == Some(true) {
        Some(Background::SystemWallpaper)
    } else {
        None
    };
    let blur = f(args, "blur").map(|b| b.clamp(0.0, 1.0));
    if background.is_none() && blur.is_none() {
        return Err("Give wallpaper, color, gradient, image or desktop".into());
    }
    p.engine.edit("Background", false, |project| {
        if let Some(background) = background {
            project.style.background = background;
        }
        if let Some(blur) = blur {
            project.style.background_blur = blur;
        }
    });
    let background = serde_json::to_value(&p.engine.project().style.background).unwrap_or_default();
    saved(&mut p, json!({ "background": background }))
}

fn undo(args: &Value, _: Progress) -> Result<Reply, String> {
    let path = project::find(s(args, "project"))?;
    let package = screenshark_core::ProjectPackage::new(&path);
    let Some(last) = project::history(&package).pop() else {
        return Err("Nothing to undo".into());
    };
    let previous: Project =
        screenshark_core::package::read_json(&last).map_err(|e| e.to_string())?;
    package.save_project(&previous).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&last);
    let p = project::open_path(&path)?;
    Ok(json!({ "ok": true, "duration": round(p.duration()), "left": project::history(&package).len() }).into())
}

// -------------------------------------------------------------------------------------------
// Seeing it

fn render_frame(args: &Value, _: Progress) -> Result<Reply, String> {
    let path = project::find(s(args, "project"))?;
    let time = f(args, "time").unwrap_or(0.0);
    let (frames, duration) = preview::render_frames(&path, &[time])?;
    let frame = frames.into_iter().next().ok_or("nothing rendered")?;
    let image =
        image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).ok_or("bad frame")?;
    let out = s(args, "out").map_or_else(
        || temp_file(&format!("frame-{}.png", Uuid::new_v4().simple())),
        PathBuf::from,
    );
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .map_err(|e| e.to_string())?;
    std::fs::write(&out, &bytes).map_err(|e| e.to_string())?;
    Ok(Reply {
        json: json!({ "path": out, "time": round(time.clamp(0.0, duration)), "duration": round(duration),
                      "width": frame.width, "height": frame.height }),
        images: vec![Image {
            mime: "image/png",
            bytes,
        }],
    })
}

fn contact_sheet(args: &Value, _: Progress) -> Result<Reply, String> {
    let path = project::find(s(args, "project"))?;
    let duration = project::open_path(&path)?.duration();
    let start = f(args, "start").unwrap_or(0.0).clamp(0.0, duration);
    let end = f(args, "end").unwrap_or(duration).clamp(start, duration);
    let count = f(args, "count").map_or(12, |n| n.clamp(1.0, 48.0) as usize);
    let columns = f(args, "columns")
        .map_or(4, |n| n.clamp(1.0, 8.0) as usize)
        .min(count);
    let times: Vec<f64> = (0..count)
        .map(|i| {
            if count == 1 {
                start
            } else {
                start + (end - start) * i as f64 / (count - 1) as f64
            }
        })
        .collect();
    let (frames, _) = preview::render_frames(&path, &times)?;
    const TILE_W: u32 = 480;
    const GAP: u32 = 8;
    let first = frames.first().ok_or("nothing rendered")?;
    let tile_h = (f64::from(TILE_W) * f64::from(first.height) / f64::from(first.width.max(1)))
        .round() as u32;
    let rows = count.div_ceil(columns) as u32;
    let mut sheet = image::RgbImage::from_pixel(
        columns as u32 * (TILE_W + GAP) + GAP,
        rows * (tile_h + GAP) + GAP,
        image::Rgb([24, 24, 27]),
    );
    for (i, frame) in frames.into_iter().enumerate() {
        let Some(img) = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels) else {
            continue;
        };
        let tile =
            image::imageops::resize(&img, TILE_W, tile_h, image::imageops::FilterType::Triangle);
        let tile = image::DynamicImage::ImageRgba8(tile).to_rgb8();
        let (col, row) = ((i % columns) as u32, (i / columns) as u32);
        image::imageops::overlay(
            &mut sheet,
            &tile,
            i64::from(GAP + col * (TILE_W + GAP)),
            i64::from(GAP + row * (tile_h + GAP)),
        );
    }
    let out = s(args, "out").map_or_else(
        || temp_file(&format!("sheet-{}.jpg", Uuid::new_v4().simple())),
        PathBuf::from,
    );
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgb8(sheet)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Jpeg,
        )
        .map_err(|e| e.to_string())?;
    std::fs::write(&out, &bytes).map_err(|e| e.to_string())?;
    let tiles: Vec<Value> = times.iter().map(|t| json!(round(*t))).collect();
    Ok(Reply {
        json: json!({ "path": out, "duration": round(duration), "columns": columns,
                      "times": tiles, "order": "left to right, top to bottom" }),
        images: vec![Image {
            mime: "image/jpeg",
            bytes,
        }],
    })
}

// -------------------------------------------------------------------------------------------
// Speech

fn transcribe(args: &Value, progress: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let audio = p
        .package
        .file(p.meta.microphone_file.as_deref())
        .or_else(|| p.package.file(p.meta.system_audio_file.as_deref()))
        .filter(|f| f.exists())
        .ok_or("This recording has no audio to transcribe")?;
    let model = prefs::get().speech_model.model();
    let dir = paths::models();
    let cancel = Arc::new(AtomicBool::new(false));
    let model_path = screenshark_transcribe::download(model, &dir, &cancel, |f| {
        progress("Downloading the speech model", f)
    })?;
    let locale = p.engine.project().style.captions.locale.clone();
    let language = screenshark_transcribe::language_for_locale(&locale);
    let words = screenshark_transcribe::transcribe(
        model,
        &model_path,
        &audio,
        language.as_deref(),
        cancel,
        |f| eprintln!("Recognizing speech… {:.0}%", f * 100.0),
    )?;
    if words.is_empty() {
        return Err("No speech found in this recording".into());
    }
    p.engine.set_transcript(&words);
    let text = transcript_text(p.engine.project());
    let count = p.engine.project().transcript.len();
    saved(&mut p, json!({ "words": count, "text": text }))
}

fn transcript_text(project: &Project) -> String {
    project
        .transcript
        .iter()
        .filter(|w| !w.is_deleted)
        .map(|w| w.text.trim())
        .collect::<Vec<_>>()
        .join(" ")
}

fn get_transcript(args: &Value, _: Progress) -> Result<Reply, String> {
    let p = project::open(args)?;
    let project = p.engine.project();
    if project.transcript.is_empty() {
        return Err("No transcript yet: run transcribe first".into());
    }
    let words: Vec<Value> = project
        .transcript
        .iter()
        .map(|w| {
            json!({ "id": w.id, "text": w.text, "start": p.output(w.start), "end": p.output(w.end),
                    "deleted": w.is_deleted, "hidden": w.is_hidden })
        })
        .collect();
    Ok(json!({ "text": transcript_text(project), "words": words }).into())
}

fn delete_words(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let ids = ids(args)?;
    if ids.is_empty() {
        return Err("`ids` is required".into());
    }
    let cut = p.engine.delete_words(&ids);
    saved(&mut p, json!({ "removedSeconds": round(cut) }))
}

fn remove_filler_words(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    if p.engine.project().transcript.is_empty() {
        return Err("No transcript yet: run transcribe first".into());
    }
    let cut = p.engine.remove_filler_words();
    saved(&mut p, json!({ "removedSeconds": round(cut) }))
}

fn tighten_pauses(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    if p.engine.project().transcript.is_empty() {
        return Err("No transcript yet: run transcribe first".into());
    }
    let cut = p.engine.tighten_pauses();
    saved(&mut p, json!({ "removedSeconds": round(cut) }))
}

// -------------------------------------------------------------------------------------------
// Cutting

/// Splits the clips at source times `a` and `b`; the clips between them.
fn split_out(p: &mut Opened, a: f64, b: f64) -> Vec<Uuid> {
    p.engine.split_at(a);
    p.engine.split_at(b);
    p.engine
        .project()
        .clips
        .iter()
        .filter(|c| c.start >= a - 1e-6 && c.end <= b + 1e-6)
        .map(|c| c.id)
        .collect()
}

fn remove_clips(p: &mut Opened, ids: &[Uuid]) -> Result<(), String> {
    if ids.len() >= p.engine.project().clips.len() {
        return Err("That would remove the whole video".into());
    }
    p.engine.select_only(None);
    for id in ids {
        p.engine.toggle_in_selection(Item::Clip(*id));
    }
    p.engine.delete_selection();
    Ok(())
}

fn cut(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let before = p.duration();
    let (a, b) = source_range(&p, args, true)?;
    let ids = split_out(&mut p, a, b);
    remove_clips(&mut p, &ids)?;
    let removed = before - p.duration();
    saved(&mut p, json!({ "removedSeconds": round(removed) }))
}

fn trim(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let (a, b) = source_range(&p, args, false)?;
    let end = p.recording_end();
    let mut gone = split_out(&mut p, 0.0, a);
    gone.extend(split_out(&mut p, b, end));
    gone.retain(|id| {
        p.engine
            .project()
            .clips
            .iter()
            .any(|c| c.id == *id && (c.end <= a + 1e-6 || c.start >= b - 1e-6))
    });
    remove_clips(&mut p, &gone)?;
    saved(&mut p, json!({}))
}

impl Opened {
    fn recording_end(&self) -> f64 {
        self.engine.recording_duration()
    }
}

fn set_speed(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let speed = need_f(args, "speed")?.clamp(0.25, 16.0);
    let whole = f(args, "start").is_none() && f(args, "end").is_none();
    let ids = if whole {
        p.engine.project().clips.iter().map(|c| c.id).collect()
    } else {
        let (a, b) = source_range(&p, args, false)?;
        split_out(&mut p, a, b)
    };
    for id in ids {
        p.engine.set_speed(speed, id, false);
    }
    saved(&mut p, json!({ "speed": speed }))
}

fn speed_up_typing(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let speed = f(args, "speed").unwrap_or(3.0).clamp(1.0, 16.0);
    let runs = p.engine.typing_runs(&p.events).len();
    if runs == 0 {
        return Err("No typing in this recording".into());
    }
    let events = p.events.clone();
    p.engine.apply_all_typing_speed_ups(&events, speed);
    saved(&mut p, json!({ "typingStretches": runs }))
}

fn reset_cuts(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    p.engine.reset_all_clips();
    saved(&mut p, json!({}))
}

// -------------------------------------------------------------------------------------------
// Zooms, text, masks

fn auto_zoom(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let events = p.events.clone();
    p.engine.regenerate_auto_zooms(&events);
    let zooms = p
        .engine
        .project()
        .zooms
        .iter()
        .filter(|z| z.is_auto)
        .count();
    saved(&mut p, json!({ "autoZooms": zooms }))
}

/// The item just added (it's selected), moved to `a`…`b` (kept clear of its neighbours).
fn place(p: &mut Opened, kind: TrackKind, a: f64, b: f64) -> Result<Uuid, String> {
    let id = p.engine.selection.map(Item::id).ok_or_else(|| {
        p.engine
            .status
            .take()
            .unwrap_or_else(|| "There's no room there".into())
    })?;
    p.engine.set_range(kind, id, a, b, false, "Place");
    Ok(id)
}

fn placed(p: &mut Opened, kind: TrackKind, id: Uuid) -> Value {
    let span = p.engine.spans(kind).into_iter().find(|s| s.id == id);
    match span {
        Some(s) => {
            json!({ "id": id, "start": p.nearest_output(s.start), "end": p.nearest_output(s.end) })
        }
        None => json!({ "id": id }),
    }
}

fn add_zoom(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let (a, b) = source_range(&p, args, true)?;
    p.engine.select_only(None);
    p.engine.add_zoom(a);
    let id = place(&mut p, TrackKind::Zoom, a, b)?;
    let scale = f(args, "scale").map(|s| s.clamp(1.25, 4.0));
    let target = f(args, "x").zip(f(args, "y"));
    let loupe = flag(args, "loupe");
    let instant = flag(args, "instant");
    p.engine.edit("Zoom", false, |project| {
        if let Some(z) = project.zooms.iter_mut().find(|z| z.id == id) {
            if let Some(scale) = scale {
                z.scale = scale;
            }
            z.mode = match target {
                Some((x, y)) => ZoomMode::Manual(Point::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))),
                None => ZoomMode::FollowCursor,
            };
            if let Some(loupe) = loupe {
                z.presentation = if loupe {
                    Presentation::Loupe
                } else {
                    Presentation::Classic
                };
            }
            if let Some(instant) = instant {
                z.is_instant = instant;
            }
        }
    });
    let zoom = placed(&mut p, TrackKind::Zoom, id);
    saved(&mut p, json!({ "zoom": zoom }))
}

fn add_text(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let (a, b) = source_range(&p, args, true)?;
    let text = s(args, "text").ok_or("`text` is required")?.to_string();
    let color = s(args, "color").map(hex).transpose()?;
    p.engine.select_only(None);
    p.engine.add_text(a);
    let id = place(&mut p, TrackKind::Text, a, b)?;
    let (x, y, size, background) = (
        f(args, "x"),
        f(args, "y"),
        f(args, "size"),
        flag(args, "background"),
    );
    p.engine.edit("Text", false, |project| {
        if let Some(t) = project.texts.iter_mut().find(|t| t.id == id) {
            t.text = text;
            t.position = Point::new(
                x.unwrap_or(t.position.x).clamp(0.0, 1.0),
                y.unwrap_or(t.position.y).clamp(0.0, 1.0),
            );
            if let Some(size) = size {
                t.size = size.clamp(0.01, 0.5);
            }
            if let Some(color) = color {
                t.color = color;
            }
            if let Some(background) = background {
                t.shows_background = background;
            }
        }
    });
    let item = placed(&mut p, TrackKind::Text, id);
    saved(&mut p, json!({ "text": item }))
}

fn add_mask(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    let (a, b) = source_range(&p, args, true)?;
    let kind = match s(args, "kind").unwrap_or("blur") {
        "blur" => MaskKind::Blur,
        "highlight" => MaskKind::Highlight,
        other => return Err(format!("`kind` is blur or highlight, not {other}")),
    };
    let rect = Rect {
        x: need_f(args, "x")?.clamp(0.0, 1.0),
        y: need_f(args, "y")?.clamp(0.0, 1.0),
        w: need_f(args, "width")?.clamp(0.01, 1.0),
        h: need_f(args, "height")?.clamp(0.01, 1.0),
    };
    p.engine.select_only(None);
    p.engine.add_mask(a, kind);
    let id = place(&mut p, TrackKind::Mask, a, b)?;
    p.engine.edit("Mask", false, |project| {
        if let Some(m) = project.masks.iter_mut().find(|m| m.id == id) {
            m.rect = rect;
        }
    });
    let item = placed(&mut p, TrackKind::Mask, id);
    saved(&mut p, json!({ "mask": item }))
}

fn remove_items(args: &Value, _: Progress) -> Result<Reply, String> {
    let mut p = project::open(args)?;
    if let Some(all) = s(args, "all") {
        let kind = match all {
            "zooms" => TrackKind::Zoom,
            "texts" => TrackKind::Text,
            "masks" => TrackKind::Mask,
            "captions" => TrackKind::Caption,
            "layouts" => TrackKind::Layout,
            other => return Err(format!("Can't remove all {other}")),
        };
        p.engine.remove_all(kind);
        return saved(&mut p, json!({}));
    }
    let ids = ids(args)?;
    if ids.is_empty() {
        return Err("Give `ids`, or `all`".into());
    }
    let project = p.engine.project();
    let mut items = Vec::new();
    for id in &ids {
        let item = if project.clips.iter().any(|c| c.id == *id) {
            Item::Clip(*id)
        } else if project.zooms.iter().any(|z| z.id == *id) {
            Item::Zoom(*id)
        } else if project.texts.iter().any(|t| t.id == *id) {
            Item::Text(*id)
        } else if project.masks.iter().any(|m| m.id == *id) {
            Item::Mask(*id)
        } else if project.captions.iter().any(|c| c.id == *id) {
            Item::Caption(*id)
        } else if project.camera_layouts.iter().any(|l| l.id == *id) {
            Item::Layout(*id)
        } else {
            return Err(format!("No item {id}"));
        };
        items.push(item);
    }
    p.engine.select_only(None);
    for item in items {
        p.engine.toggle_in_selection(item);
    }
    p.engine.delete_selection();
    saved(&mut p, json!({ "removed": ids.len() }))
}

// -------------------------------------------------------------------------------------------
// Output

fn export_video(args: &Value, progress: Progress) -> Result<Reply, String> {
    let path = project::find(s(args, "project"))?;
    let gif = s(args, "format").is_some_and(|f| f.eq_ignore_ascii_case("gif"));
    let mut settings = if gif {
        ExportPrefs::GIF_DEFAULTS
    } else {
        ExportPrefs {
            resolution: 1080,
            ..ExportPrefs::default()
        }
    };
    settings.format = if gif { Format::Gif } else { Format::Mp4 };
    settings.clipboard = false;
    if let Some(r) = f(args, "resolution") {
        settings.resolution = r.clamp(240.0, 2160.0) as u32;
    }
    if let Some(fps) = f(args, "fps") {
        settings.frame_rate = fps.clamp(10.0, 60.0) as u32;
    }
    if let Some(q) = s(args, "quality") {
        settings.quality = match q {
            "studio" => Quality::Studio,
            "social" => Quality::Social,
            "web" => Quality::Web,
            "web_low" => Quality::WebLow,
            other => return Err(format!("Unknown quality {other}")),
        };
    }
    if let Some(c) = flag(args, "captions") {
        settings.captions = c;
    }
    let out = s(args, "out").map(PathBuf::from);
    if let Some(dir) = out
        .as_deref()
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
    {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let files = export::export_blocking(&path, &settings, out.as_deref(), |f| {
        progress("Exporting", f)
    })?;
    let sizes: Vec<Value> = files
        .iter()
        .map(|f| json!({ "path": f, "bytes": std::fs::metadata(f).map_or(0, |m| m.len()) }))
        .collect();
    Ok(json!({ "ok": true, "files": sizes }).into())
}

fn share_video(args: &Value, progress: Progress) -> Result<Reply, String> {
    let path = project::find(s(args, "project"))?;
    let account = screenshark_project::account::share_account()
        .ok_or("Not signed in: run `screenshark login` (it opens the browser), or sign in to the ScreenShark app")?;
    let title = s(args, "title").map_or_else(
        || screenshark_core::ProjectPackage::new(&path).name(),
        String::from,
    );
    let shared = share::share_blocking(&path, &title, &account, |u| match u {
        share::Update::Link(url) => eprintln!("Link: {url}"),
        share::Update::Progress(f) => progress("Sharing", f),
    })?;
    Ok(json!({ "ok": true, "url": shared.url, "file": shared.file }).into())
}
