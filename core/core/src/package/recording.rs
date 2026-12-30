//! The raw capture: `recording/recording.json`, the input events and the cursor images.

use serde::{Deserialize, Serialize};

use super::json::Timestamp;
use crate::geometry::{Point, Rect, Size};
use crate::pointer::{self, MouseButton};
use crate::scene::{CursorImage, KeyPress};

fn version() -> u32 {
    1
}

fn screen_file() -> String {
    "screen.mov".into()
}

fn events_file() -> String {
    "events.json".into()
}

fn cursors_file() -> String {
    "cursors.json".into()
}

/// The media captured by one recording session (`recording/recording.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingMetadata {
    #[serde(default = "version")]
    pub version: u32,
    pub created_at: Timestamp,
    /// Seconds of captured media, pauses excluded.
    pub duration: f64,
    /// Captured region in global display points, top-left origin.
    pub capture_rect: Rect,
    /// Pixels per point of the screen video.
    pub point_scale: f64,
    /// Pixel size of the screen video.
    pub screen_size: Size,
    pub frame_rate: u32,
    #[serde(rename = "displayID", default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<u32>,
    #[serde(rename = "windowID", default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    /// Display, window or app name.
    pub source_name: String,
    /// Whether the text caret was tracked; `None` in older recordings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_tracked: Option<bool>,
    /// Flags added while recording (seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markers: Option<Vec<f64>>,

    #[serde(default = "screen_file")]
    pub screen_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub microphone_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_audio_file: Option<String>,
    #[serde(default = "events_file")]
    pub events_file: String,
    #[serde(default = "cursors_file")]
    pub cursors_file: String,
}

impl RecordingMetadata {
    /// The facts the scene needs.
    pub fn to_scene(&self) -> crate::scene::Recording {
        crate::scene::Recording {
            duration: self.duration,
            capture_size: Size::new(self.capture_rect.w, self.capture_rect.h),
            point_scale: self.point_scale,
            screen_pixel_size: self.screen_size,
        }
    }
}

/// A sampled pointer position, in points from the captured region's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MouseSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    /// Index into the cursor images, `-1` = unknown.
    pub cursor: i32,
}

/// A mouse button press.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickEvent {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    /// Release time, if seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_t: Option<f64>,
}

/// A key press.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEvent {
    pub t: f64,
    /// Platform key code.
    pub key_code: i64,
    /// What the key shows, e.g. `"a"`, `"⏎"`, `"Space"`.
    pub label: String,
    /// Bitwise OR of the [`MOD_*`](crate::scene::MOD_COMMAND) constants.
    pub modifiers: u32,
    /// An auto-repeat of a held key (shown with its shortcut, not counted as typing).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
}

/// Where keyboard focus was, in capture points.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FocusSample {
    pub t: f64,
    /// The text insertion point, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caret: Option<Rect>,
    /// The focused element's frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<Rect>,
}

/// Everything the user did during the recording (`events.json`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct InputEvents {
    #[serde(default)]
    pub mouse: Vec<MouseSample>,
    #[serde(default)]
    pub clicks: Vec<ClickEvent>,
    #[serde(default)]
    pub keys: Vec<KeyEvent>,
    #[serde(default)]
    pub focus: Vec<FocusSample>,
}

impl InputEvents {
    /// Pointer samples as the scene takes them.
    pub fn mouse_samples(&self) -> Vec<pointer::MouseSample> {
        self.mouse
            .iter()
            .map(|m| pointer::MouseSample {
                t: m.t,
                x: m.x,
                y: m.y,
                cursor: m.cursor,
            })
            .collect()
    }

    /// Clicks as the scene takes them.
    pub fn scene_clicks(&self) -> Vec<pointer::Click> {
        self.clicks
            .iter()
            .map(|c| pointer::Click {
                t: c.t,
                x: c.x,
                y: c.y,
                button: c.button,
                up_t: c.up_t,
            })
            .collect()
    }

    /// Key presses as the scene takes them.
    pub fn key_presses(&self) -> Vec<KeyPress> {
        self.keys
            .iter()
            .map(|k| KeyPress {
                t: k.t,
                label: k.label.clone(),
                modifiers: k.modifiers,
                repeat: k.repeat,
            })
            .collect()
    }
}

/// One distinct cursor image seen during recording (an entry of `cursors.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorImageInfo {
    pub id: i32,
    /// PNG file in the `cursors` folder.
    pub file: String,
    /// Hotspot in points from the image's top-left corner.
    pub hotspot: Point,
    /// Size in points.
    pub size: Size,
    /// Height of the drawn part as a fraction of the image height; `None` in older recordings.
    #[serde(
        rename = "visibleHeight01",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub visible_height: Option<f64>,
}

impl CursorImageInfo {
    /// The image as the scene takes it.
    pub fn to_scene(&self) -> CursorImage {
        CursorImage {
            id: self.id,
            hotspot: self.hotspot,
            size: self.size,
            visible_height: self.visible_height,
            kind: None,
        }
    }
}
