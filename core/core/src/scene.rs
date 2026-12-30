//! The scene: everything needed to describe any output frame.

use std::collections::HashMap;

use unicode_segmentation::UnicodeSegmentation;

use crate::captions::CaptionLine;
use crate::geometry::{Point, Rect, Size, StageGeometry, clamp, fit, intersection, zoom_area};
use crate::layout::{
    FaceSample, FaceTrack, LayoutState, hidden_ranges, layout_track, split_stage_aspect,
    stage_aspect,
};
use crate::model::{
    AspectChoice, CameraLayout, CaptionEntrance, CaptionGrowth, CaptionReveal, CaptionTheme,
    ClickEffect, Color, CursorTheme, Mask, MaskKind, Presentation, Project, ShadowMode,
};
use crate::motion::{Frame, Motion};
use crate::pointer::{Click, MouseSample, RawInput};
use crate::rotation::radians;
use crate::spring::{Lerp, SampledTrack, SpringParams};
use crate::timeline::{TimeRange, Timeline};

/// Modifier bit: command.
pub const MOD_COMMAND: u32 = 1;
/// Modifier bit: option.
pub const MOD_OPTION: u32 = 2;
/// Modifier bit: control.
pub const MOD_CONTROL: u32 = 4;
/// Modifier bit: shift.
pub const MOD_SHIFT: u32 = 8;
/// Modifier bit: function.
pub const MOD_FUNCTION: u32 = 16;
/// Modifier bit: caps lock (Screen Studio shows it as a modifier, ⇪).
pub const MOD_CAPS: u32 = 32;

/// A recorded key press.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyPress {
    pub t: f64,
    /// What the key shows, e.g. `"a"`, `"Space"`, `"⏎"`.
    pub label: String,
    /// Bitwise OR of the `MOD_*` constants.
    pub modifiers: u32,
    /// An auto-repeat of a held key.
    pub repeat: bool,
}

impl KeyPress {
    /// Whether the press has command, option or control.
    pub fn is_shortcut(&self) -> bool {
        self.modifiers & (MOD_COMMAND | MOD_OPTION | MOD_CONTROL) != 0
    }
}

/// `⌘⌥⌃⇧` for the modifier bits present, in that order. Fn isn't shown (macOS sets it for
/// arrows, F-keys and the like), as in Screen Studio.
pub fn modifier_symbols(modifiers: u32) -> String {
    [
        (MOD_CAPS, '⇪'),
        (MOD_COMMAND, '⌘'),
        (MOD_OPTION, '⌥'),
        (MOD_CONTROL, '⌃'),
        (MOD_SHIFT, '⇧'),
    ]
    .iter()
    .filter(|(bit, _)| modifiers & bit != 0)
    .map(|(_, sym)| sym)
    .collect()
}

/// A cursor image recorded with the session (sizes in points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorImage {
    pub id: i32,
    pub hotspot: Point,
    pub size: Size,
    /// Fraction of the image height that is drawn.
    pub visible_height: Option<f64>,
    /// What it shows, worked out from its picture (for a cursor set to stand in for it).
    pub kind: Option<CursorKind>,
}

/// What a cursor shows: the kinds a cursor set draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Arrow,
    /// The pointing hand over links and buttons.
    Pointer,
    /// The text beam.
    Text,
    Crosshair,
    ResizeEw,
    ResizeNs,
    ResizeNwse,
    ResizeNesw,
    NotAllowed,
}

impl CursorKind {
    pub const ALL: [CursorKind; 9] = [
        CursorKind::Arrow,
        CursorKind::Pointer,
        CursorKind::Text,
        CursorKind::Crosshair,
        CursorKind::ResizeEw,
        CursorKind::ResizeNs,
        CursorKind::ResizeNwse,
        CursorKind::ResizeNesw,
        CursorKind::NotAllowed,
    ];

    /// Its drawn box and hotspot, in points.
    pub fn geometry(self) -> (Size, Point) {
        match self {
            CursorKind::Arrow => (Size::new(18.0, 24.0), Point::new(2.0, 2.0)),
            CursorKind::Pointer => (Size::new(24.0, 24.0), Point::new(9.5, 2.5)),
            CursorKind::Text => (Size::new(12.0, 24.0), Point::new(6.0, 12.0)),
            _ => (Size::new(24.0, 24.0), Point::new(12.0, 12.0)),
        }
    }
}

/// The first of the drawn cursor sets' ids (see [`set_cursor_id`]).
const CURSOR_SET: i32 = -200;

/// The id of a drawn cursor set's image of `kind`.
pub fn set_cursor_id(light: bool, kind: CursorKind) -> i32 {
    let i = CursorKind::ALL.iter().position(|k| *k == kind).unwrap_or(0) as i32;
    CURSOR_SET - i32::from(light) * 16 - i
}

/// Which drawn set image `id` is: light or not, and its kind.
pub fn set_cursor_of(id: i32) -> Option<(bool, CursorKind)> {
    let n = CURSOR_SET - id;
    let (light, i) = (n / 16, n % 16);
    (n >= 0 && light <= 1)
        .then(|| CursorKind::ALL.get(i as usize).map(|k| (light == 1, *k)))
        .flatten()
}

/// Every drawn set image's id.
pub fn set_cursor_ids() -> impl Iterator<Item = i32> {
    [false, true]
        .into_iter()
        .flat_map(|light| CursorKind::ALL.into_iter().map(move |k| set_cursor_id(light, k)))
}

/// Built-in arrow cursor id.
pub const CURSOR_ARROW: i32 = -100;
/// Built-in dot cursor id.
pub const CURSOR_DOT: i32 = -101;
/// Built-in light arrow cursor id.
pub const CURSOR_ARROW_LIGHT: i32 = -102;
/// Built-in minimal pointer id.
pub const CURSOR_MINIMAL: i32 = -103;

fn built_in_cursor(theme: CursorTheme) -> (i32, Size, Point) {
    let pointer = |id| (id, Size::new(18.0, 24.0), Point::new(2.0, 2.0));
    match theme {
        CursorTheme::Dot => (CURSOR_DOT, Size::new(22.0, 22.0), Point::new(11.0, 11.0)),
        CursorTheme::ArrowLight => pointer(CURSOR_ARROW_LIGHT),
        CursorTheme::Minimal => pointer(CURSOR_MINIMAL),
        CursorTheme::Arrow | CursorTheme::Recorded => pointer(CURSOR_ARROW),
        CursorTheme::Set | CursorTheme::SetLight => {
            let (size, hot) = CursorKind::Arrow.geometry();
            (set_cursor_id(theme == CursorTheme::SetLight, CursorKind::Arrow), size, hot)
        }
    }
}

/// A device frame drawn around the screen, in device units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceFrame {
    pub width: f64,
    pub height: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub screen_radius: f64,
    pub body_radius: f64,
}

/// Facts about the recording itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Recording {
    /// Seconds.
    pub duration: f64,
    /// Capture size in points.
    pub capture_size: Size,
    /// Pixels per point.
    pub point_scale: f64,
    /// Screen size in pixels.
    pub screen_pixel_size: Size,
}

/// Everything a scene is built from.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneInputs {
    pub recording: Recording,
    pub mouse: Vec<MouseSample>,
    pub clicks: Vec<Click>,
    pub keys: Vec<KeyPress>,
    pub cursor_images: Vec<CursorImage>,
    /// Built-in cursor id → visible height fraction.
    pub built_in_visible_heights: Vec<(i32, f64)>,
    pub project: Project,
    /// Caption lines as laid out by the platform.
    pub caption_lines: Vec<CaptionLine>,
    pub has_camera: bool,
    /// Face positions in the camera frame; empty = none.
    pub faces: Vec<FaceSample>,
    pub silences: Vec<TimeRange>,
    pub device: Option<DeviceFrame>,
    /// Width / height of the webcam's video, if known.
    pub camera_aspect: Option<f64>,
    /// When something lit up under the moving mouse, and where (capture points).
    pub hovers: Vec<(f64, Point)>,
}

/// The cursor as drawn in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorDescription {
    pub image_id: i32,
    /// Normalized to the screen rect.
    pub hotspot: Point,
    pub previous_hotspot: Point,
    /// Fraction of the screen rect.
    pub size: Size,
    /// Hotspot position within the image, normalized.
    pub anchor: Point,
    pub rotation: f64,
    pub opacity: f64,
    /// How soft it is as it fades out, output pixels.
    pub blur: f64,
    /// For motion blur: its size a frame earlier as a multiple of `size`, and its rotation then.
    pub previous_scale: f64,
    pub previous_rotation: f64,
}

/// A click effect in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickMark {
    /// Normalized to the screen rect.
    pub position: Point,
    /// Seconds since the press.
    pub age: f64,
}

/// The camera as drawn in one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraDescription {
    /// Output pixels.
    pub rect: Rect,
    pub corner_radius: f64,
    pub opacity: f64,
    pub mirror: bool,
    /// The frame's shadow, sized for the camera: opacity, blur and offset in output pixels.
    /// Directional when the frame's is.
    pub shadow: f64,
    pub shadow_blur: f64,
    pub shadow_offset: Point,
    pub cutout: f64,
    pub cutout_softness: f64,
    /// How far the cut-out edge is pulled in (output pixels).
    pub edge_inset: f64,
    /// Normalized point of the camera frame (the cropped part) to keep in view.
    pub focus: Point,
    pub lut_intensity: f64,
    pub sharpen: f64,
    /// The part of the webcam's picture shown, normalized to it.
    pub crop: Rect,
}

/// Kind of a text overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Text,
    Caption,
    Keystroke,
}

/// One word of a caption overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayWord {
    pub text: String,
    pub opacity: f64,
    /// Output pixels, downward.
    pub offset_y: f64,
    /// Output pixels, rightward (a word sliding in).
    pub offset_x: f64,
    /// Spoken already (the box grows over shown words).
    pub shown: bool,
}

/// One keycap of a shortcut overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlayKey {
    /// The word (a modifier's "command"), or the key itself when centred.
    pub label: String,
    /// A modifier's or named key's symbol, drawn at its top.
    pub symbol: Option<String>,
    pub placement: KeyPlacement,
    /// Width as a multiple of the key height.
    pub width: f64,
    pub opacity: f64,
    /// Output pixels, downward.
    pub offset_y: f64,
    /// Output pixels, rightward (a keycap kept from the shortcut before sliding into place).
    pub offset_x: f64,
}

/// Where a keycap's label goes (Screen Studio's): in the middle; the word bottom left under
/// the symbol top left; or both centred (space).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyPlacement {
    #[default]
    Center,
    BottomLeft,
    BottomCenter,
}

/// A keycap of a shortcut: symbol, label, where the label goes, width in key heights.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyCap {
    pub symbol: Option<String>,
    pub label: String,
    pub placement: KeyPlacement,
    pub width: f64,
}

/// Text drawn over the frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub kind: OverlayKind,
    pub text: String,
    /// Output pixels.
    pub center: Point,
    pub font_size: f64,
    pub color: Color,
    pub shows_background: bool,
    pub opacity: f64,
    /// Per-word state; empty except for captions.
    pub words: Vec<OverlayWord>,
    pub growth: CaptionGrowth,
    /// Output pixels per 1080p pixel (captions), else 1.
    pub unit: f64,
    /// Output-pixel region a caption box or key row is fitted into.
    pub area: Rect,
    /// Where the caption box or key row sits in `area`, 0…1 per axis.
    pub anchor: Point,
    /// Keycaps, for keystroke overlays.
    pub keys: Vec<OverlayKey>,
}

/// Everything a renderer needs to draw one output frame. Rects are in output pixels
/// unless noted.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameDescription {
    pub screen_rect: Rect,
    /// Motion-blur trail end for the screen.
    pub previous_screen_rect: Rect,
    pub background_rect: Rect,
    pub previous_background_rect: Rect,
    pub background_blur_mix: f64,
    pub corner_radius: f64,
    pub screen_opacity: f64,
    pub shadow_opacity: f64,
    pub shadow_blur: f64,
    pub shadow_offset: Point,
    pub shadow_directional: bool,
    /// Unit vector the shadow falls along (from the shadow angle), also with zero distance.
    pub shadow_direction: Point,
    /// The inset's thickness around the screen, output pixels; 0 = none.
    pub border_width: f64,
    pub border_color: Color,
    /// How far the inset plate is shifted from the screen's centre, output pixels.
    pub border_offset: Point,
    /// Part of the recording texture shown (normalized).
    pub screen_uv: Rect,
    pub clicks: Vec<ClickMark>,
    /// At most four, normalized to the screen rect.
    pub blur_masks: Vec<Rect>,
    /// Each blur mask's opacity (as it fades in and out).
    pub blur_opacity: Vec<f64>,
    /// The masks' corner radius, in output pixels.
    pub mask_radius: f64,
    pub highlight: Option<Rect>,
    pub highlight_opacity: f64,
    pub loupe_center: Point,
    pub loupe_radius: f64,
    pub loupe_magnification: f64,
    pub loupe_amount: f64,
    /// `(screen_x / screen_width, screen_y / screen_height, width / screen_width,
    /// height / screen_height)` with a device.
    pub device_insets: Option<Rect>,
    pub device_radius: f64,
    pub cursor: Option<CursorDescription>,
    pub camera: Option<CameraDescription>,
    pub overlays: Vec<Overlay>,
}

/// A project prepared for describing output frames.
#[derive(Debug, Clone)]
pub struct Scene {
    inputs: SceneInputs,
    timeline: Timeline,
    stage: StageGeometry,
    framed: Size,
    /// The cropped part of the capture (points): what the motion and layout work in.
    capture: Size,
    layout: SampledTrack<LayoutState>,
    motion: Motion,
    faces: FaceTrack,
    built_in_heights: HashMap<i32, f64>,
}

fn scale_rect(r: Rect, sx: f64, sy: f64) -> Rect {
    Rect::new(r.x * sx, r.y * sy, r.w * sx, r.h * sy)
}

/// About how much of `r` a circle covers, from an 8 × 8 grid of points.
fn loupe_coverage(r: Rect, center: Point, radius: f64) -> f64 {
    const N: usize = 8;
    let inside = (0..N * N)
        .filter(|i| {
            let p = Point::new(
                r.x + r.w * ((i % N) as f64 + 0.5) / N as f64,
                r.y + r.h * ((i / N) as f64 + 0.5) / N as f64,
            );
            p.distance(center) <= radius
        })
        .count();
    inside as f64 / (N * N) as f64
}

/// Grows the area so a device frame plus padding fits around the screen.
fn leave_room(stage: &StageGeometry, framed: Size, device: &DeviceFrame, area: Rect) -> Rect {
    let fitted = fit(framed, zoom_area(stage, area));
    let k = fitted.w / device.width.max(1.0);
    let content = Rect::new(
        fitted.x + device.screen_x * k,
        fitted.y + device.screen_y * k,
        device.screen_width * k,
        device.screen_height * k,
    );
    let p = stage.padding.abs();
    let shrink = 1.0 / (1.0 + 2.0 * p);
    let grow = content.w.min(content.h) * (1.0 - shrink) / (2.0 * shrink);
    Rect::new(
        content.x - grow,
        content.y - grow,
        content.w + 2.0 * grow,
        content.h + 2.0 * grow,
    )
}

/// Seconds after an instant zoom ends during which the screen is not motion blurred.
const INSTANT_BLUR_GUARD: f64 = 0.05;
/// Background blur while zoomed, in stage units per zoom level, when the background isn't
/// blurred already.
pub const ZOOM_BLUR_PER_LEVEL: f64 = 8.0;

/// The deepest zoom the background's zoom blur is prepared for: the largest enabled zoom
/// scale, at least 2×. The zoomed background is blurred by
/// [`ZOOM_BLUR_PER_LEVEL`] × this many stage units and blended in by
/// `zoom × min(zoom − 1, 1) / peak`.
pub fn zoom_blur_peak(scales: impl IntoIterator<Item = f64>) -> f64 {
    scales.into_iter().filter(|s| s.is_finite()).fold(2.0, f64::max)
}

/// How long a mask fades in and out (s).
const MASK_FADE: f64 = 0.2;
/// Masks closer than this (s) morph from one to the next.
const MASK_MORPH: f64 = 0.4;
/// Masks' corner radius, in recording points.
const MASK_RADIUS: f64 = 16.0;
/// How long a caption line lingers after its end while it springs out (s).
const CAPTION_OUT: f64 = 0.6;
/// Caption words and boxes spring in with this.
const CAPTION_SPRING: SpringParams = SpringParams::new(425.0, 12.0, 1.5);
/// Captions sit in the stage inset by this fraction of its shorter side.
const CAPTION_INSET: f64 = 0.1;
/// How far a sliding caption word starts to the right (1080p pixels).
const CAPTION_SLIDE: f64 = 40.0;
/// Shortcut keys spring up with this.
const KEYS_SPRING: SpringParams = SpringParams::new(300.0, 2.0, 1.5);
/// Shortcuts sit in the stage inset by this fraction of its shorter side.
const KEYS_INSET: f64 = 0.05;
/// A shortcut shows this long before its first press (s).
const KEYS_LEAD: f64 = 0.1;
/// …and stays this long after its last press (s).
const KEYS_HOLD: f64 = 1.5;
/// Delay between the keys of a shortcut coming in (s).
const KEYS_STAGGER: f64 = 0.06;
/// Fade in, fade out and cross-fade time (s).
const KEYS_FADE: f64 = 0.1;
/// How far keys rise as they come in, as a fraction of their height.
const KEYS_TRAVEL: f64 = 0.033;
/// A shortcut comes in no sooner than this after the one before started (s).
const KEYS_MIN_GAP: f64 = 0.8;

impl Scene {
    /// Builds the scene: layout track and motion simulation.
    pub fn new(inputs: SceneInputs) -> Self {
        let project = &inputs.project;
        let rec = inputs.recording;
        let style = &project.style;
        // The crop stands in for the whole capture: pointer positions are moved into it.
        let crop = style.frame.crop;
        let capture = Size::new(rec.capture_size.w * crop.w, rec.capture_size.h * crop.h);
        let (ox, oy) = (rec.capture_size.w * crop.x, rec.capture_size.h * crop.y);
        let cw = capture.w;

        let framed = match &inputs.device {
            Some(d) => {
                let k = cw / d.screen_width.max(1.0);
                Size::new(d.width * k, d.height * k)
            }
            None => capture,
        };
        let padding = style.frame.padding;
        let cam = &style.camera;
        let aspect = if style.frame.aspect == AspectChoice::Auto
            && inputs.has_camera
            && cam.is_visible
            && cam.default_layout == CameraLayout::SideBySide
        {
            let pad = if cam.split.padded { padding } else { 0.0 };
            split_stage_aspect(framed.w / framed.h.max(1.0), pad)
        } else {
            stage_aspect(framed, style.frame.aspect, padding)
        };
        let stage = StageGeometry {
            size: Size::new(1080.0 * aspect, 1080.0),
            padding,
        };
        let hidden = hidden_ranges(&inputs.silences, style.camera.hide_during_silence);
        let layout = layout_track(
            project,
            padding,
            rec.duration,
            inputs.has_camera,
            aspect,
            framed.w / framed.h.max(1.0),
            // The cropped webcam's shape.
            inputs
                .camera_aspect
                .map(|a| a * style.camera.crop.w / style.camera.crop.h.max(1e-6)),
            &hidden,
        );

        let (w, h) = (stage.size.w, stage.size.h);
        let device = inputs.device;
        let area_at = |s: f64| {
            let l = layout.value_at(s);
            let area = scale_rect(l.screen_area, w, h);
            match &device {
                Some(d) => (leave_room(&stage, framed, d, area), 0.0),
                None => (area, l.screen_cover),
            }
        };
        let camera_at = |s: f64| {
            let l = layout.value_at(s);
            (l.camera_opacity > 0.5
                && l.screen_opacity > 0.5
                && l.screen_area.w > 0.99
                && l.screen_area.h > 0.99
                && (l.camera_rect.w < 0.99 || l.camera_rect.h < 0.99))
                .then(|| scale_rect(l.camera_rect, w, h))
        };
        let raw = RawInput {
            mouse: inputs
                .mouse
                .iter()
                .map(|m| MouseSample {
                    x: m.x - ox,
                    y: m.y - oy,
                    ..*m
                })
                .collect(),
            clicks: inputs
                .clicks
                .iter()
                .map(|c| Click {
                    x: c.x - ox,
                    y: c.y - oy,
                    ..c.clone()
                })
                .collect(),
            // Typing (which hides the cursor) is presses, not a held key's repeats.
            keys: inputs.keys.iter().filter(|k| !k.repeat).map(|k| k.t).collect(),
            hovers: inputs
                .hovers
                .iter()
                .map(|&(t, p)| (t, Point::new(p.x - ox, p.y - oy)))
                .collect(),
        };
        let motion = Motion::simulate(&raw, capture, project, stage, area_at, camera_at);

        Scene {
            timeline: Timeline::new(&project.clips),
            faces: FaceTrack {
                samples: inputs.faces.clone(),
            },
            built_in_heights: inputs.built_in_visible_heights.iter().copied().collect(),
            stage,
            framed,
            capture,
            layout,
            motion,
            inputs,
        }
    }

    /// Stage size `(W, H)` in stage units (height 1080).
    pub fn stage_size(&self) -> Size {
        self.stage.size
    }

    /// The precomputed motion.
    pub fn motion(&self) -> &Motion {
        &self.motion
    }

    /// The precomputed layout track (source time).
    pub fn layout(&self) -> &SampledTrack<LayoutState> {
        &self.layout
    }

    /// The inputs the scene was built from.
    pub fn inputs(&self) -> &SceneInputs {
        &self.inputs
    }

    /// Length of the output in seconds.
    pub fn duration(&self) -> f64 {
        self.timeline.duration
    }

    /// The source time shown at output time `t`.
    pub fn source_time(&self, t: f64) -> f64 {
        self.timeline.source_time(t)
    }

    /// Describes the frame at output time `t` for an output of `output` pixels.
    pub fn describe(&self, t: f64, output: Size) -> FrameDescription {
        let inputs = &self.inputs;
        let style = &inputs.project.style;
        let frame_style = &style.frame;
        let rec = inputs.recording;
        let (cw, ch) = (self.capture.w, self.capture.h);
        let (pw, ph) = (rec.screen_pixel_size.w, rec.screen_pixel_size.h);
        let (w, h) = (self.stage.size.w, self.stage.size.h);
        let (wo, ho) = (output.w, output.h);

        let s = self.timeline.source_time(t);
        let (kx, ky) = (wo / w, ho / h);
        let out = |r: Rect| scale_rect(r, kx, ky);
        let now = self.motion.frame_at(t);
        let prev = self.motion.previous_frame_at(t);
        let m = style.zoom.motion_blur;
        // An instant zoom snaps; blurring the snap would smear the whole frame.
        let snapping = inputs.project.zooms.iter().any(|z| {
            z.is_enabled
                && z.is_instant
                && z.presentation == Presentation::Classic
                && z.start <= s
                && s <= z.end + INSTANT_BLUR_GUARD
        });
        let screen_m = if snapping { 0.0 } else { m };

        let screen = out(now.screen_rect);
        let screen_trail = Rect::lerp(&screen, &out(prev.screen_rect), screen_m);
        let background = out(now.background_rect);
        // The backdrop isn't motion-blurred, only drawn where it is now.
        let background_trail = background;

        let lay = self.layout.value_at(s);
        let mut layout_area = scale_rect(lay.screen_area, w, h);
        if let Some(d) = &inputs.device {
            layout_area = leave_room(&self.stage, self.framed, d, layout_area);
        }
        let initial = fit(self.capture, zoom_area(&self.stage, layout_area));
        let zoom_ratio = now.screen_rect.w / initial.w.max(1.0);

        // A split screen covers its part: cropped to it, showing that much less of the
        // recording (`cut`, a fraction of what the screen shows).
        let (screen, screen_trail, cut) = if lay.screen_cover > 0.001 && inputs.device.is_none() {
            let clip = out(zoom_area(&self.stage, layout_area));
            let shown = intersection(screen, clip);
            let part = |r: Rect| {
                Rect::new(
                    (shown.x - r.x) / r.w.max(1e-9),
                    (shown.y - r.y) / r.h.max(1e-9),
                    shown.w / r.w.max(1e-9),
                    shown.h / r.h.max(1e-9),
                )
            };
            let f = part(screen);
            let trail = Rect::new(
                screen_trail.x + f.x * screen_trail.w,
                screen_trail.y + f.y * screen_trail.h,
                f.w * screen_trail.w,
                f.h * screen_trail.h,
            );
            (shown, trail, f)
        } else {
            (screen, screen_trail, Rect::new(0.0, 0.0, 1.0, 1.0))
        };

        // `local`: the inset within the crop, for positions from the motion (in the crop);
        // `uv`: the same on the whole recording, for sampling it and for masks.
        let crop = frame_style.crop;
        let ix = frame_style.inset / (pw * crop.w).max(1.0);
        let iy = frame_style.inset / (ph * crop.h).max(1.0);
        let inset = Rect::new(
            ix,
            iy,
            (1.0 - 2.0 * ix).max(0.01),
            (1.0 - 2.0 * iy).max(0.01),
        );
        let local = Rect::new(
            inset.x + cut.x * inset.w,
            inset.y + cut.y * inset.h,
            cut.w * inset.w,
            cut.h * inset.h,
        );
        let uv = Rect::new(
            crop.x + local.x * crop.w,
            crop.y + local.y * crop.h,
            local.w * crop.w,
            local.h * crop.h,
        );
        let to_screen = |x: f64, y: f64| {
            Point::new(
                (x / cw.max(1.0) - local.x) / local.w,
                (y / ch.max(1.0) - local.y) / local.h,
            )
        };

        // Output pixels per recording point of the shown (cropped) capture.
        let points = screen.w / (cw * local.w).max(1e-6);
        let corner_radius = match &inputs.device {
            Some(d) => d.screen_radius / d.screen_width.max(1.0) * screen.w,
            None if frame_style.padding > 0.0 => frame_style.corner_radius * points,
            None => 0.0,
        };
        let a = radians(frame_style.shadow_angle);
        let shadow_direction = Point::new(a.cos(), a.sin());
        let shadow_offset = Point::new(
            a.cos() * frame_style.shadow_distance * kx,
            a.sin() * frame_style.shadow_distance * ky,
        );

        let cursor = self.describe_cursor(&now, &prev, local, m, ky);
        let clicks = self.describe_clicks(s, &to_screen);
        let (blur_masks, blur_opacity, highlight, highlight_opacity) = self.describe_masks(s, uv);

        let loupe_center = Point::new(
            screen.x + now.loupe.center.x * screen.w,
            screen.y + now.loupe.center.y * screen.h,
        );
        let loupe_radius = now.loupe.radius * wo.min(ho) / 2.0;

        let camera = self.describe_camera(s, &lay, output, &now, (loupe_center, loupe_radius), initial.w);

        let border = &frame_style.border;
        // Only where the background shows around the screen.
        let background_shows = initial.w < w - 0.5 || initial.h < h - 0.5;
        let border_width = if border.is_visible && inputs.device.is_none() && background_shows {
            border.size * points
        } else {
            0.0
        };
        let border_offset = Point::new(
            (1.0 - 2.0 * border.origin.x) * border_width,
            (1.0 - 2.0 * border.origin.y) * border_width,
        );
        let (device_insets, device_radius) = match &inputs.device {
            Some(d) => (
                Some(Rect::new(
                    d.screen_x / d.screen_width,
                    d.screen_y / d.screen_height,
                    d.width / d.screen_width,
                    d.height / d.screen_height,
                )),
                d.body_radius / d.width,
            ),
            None => (None, 0.0),
        };

        FrameDescription {
            screen_rect: screen,
            previous_screen_rect: screen_trail,
            background_rect: background,
            previous_background_rect: background_trail,
            background_blur_mix: {
                let z = zoom_ratio.max(1.0);
                let peak = zoom_blur_peak(
                    inputs.project.zooms.iter().filter(|z| z.is_enabled).map(|z| z.scale),
                );
                (z * (z - 1.0).min(1.0) / peak + now.loupe.amount * 0.35).min(1.0)
            },
            corner_radius,
            screen_opacity: lay.screen_opacity,
            shadow_opacity: frame_style.shadow,
            shadow_blur: frame_style.shadow_blur * 8.0 * zoom_ratio * ky,
            shadow_offset,
            shadow_directional: frame_style.shadow_mode == ShadowMode::Directional,
            shadow_direction,
            border_width,
            border_offset,
            border_color: Color::new(
                border.color.r,
                border.color.g,
                border.color.b,
                border.opacity,
            ),
            screen_uv: uv,
            clicks,
            blur_masks,
            blur_opacity,
            mask_radius: MASK_RADIUS * points,
            highlight,
            highlight_opacity,
            loupe_center,
            loupe_radius,
            loupe_magnification: now.loupe.magnification,
            loupe_amount: now.loupe.amount,
            device_insets,
            device_radius,
            cursor,
            camera,
            overlays: self.describe_overlays(s, output, lay.screen_opacity),
        }
    }

    fn describe_cursor(
        &self,
        now: &Frame,
        prev: &Frame,
        uv: Rect,
        m: f64,
        ky: f64,
    ) -> Option<CursorDescription> {
        let cs = &self.inputs.project.style.cursor;
        if !cs.is_visible || now.cursor_opacity <= 0.01 {
            return None;
        }
        let info = self
            .inputs
            .cursor_images
            .iter()
            .find(|c| c.id == now.cursor_id);
        let recorded_info =
            info.filter(|_| cs.theme == CursorTheme::Recorded && !cs.always_pointer);
        let (image_id, pts, hot, visible) = match recorded_info {
            Some(info) => (
                now.cursor_id,
                info.size,
                info.hotspot,
                info.visible_height.unwrap_or(1.0),
            ),
            // A set: its picture of what the recorded cursor shows (always the arrow with
            // "always use pointer").
            None if matches!(cs.theme, CursorTheme::Set | CursorTheme::SetLight) => {
                let kind = if cs.always_pointer {
                    CursorKind::Arrow
                } else {
                    info.and_then(|i| i.kind).unwrap_or_default()
                };
                let id = set_cursor_id(cs.theme == CursorTheme::SetLight, kind);
                let (pts, hot) = kind.geometry();
                (
                    id,
                    pts,
                    hot,
                    self.built_in_heights.get(&id).copied().unwrap_or(1.0),
                )
            }
            None => {
                let (id, pts, hot) = built_in_cursor(cs.theme);
                (
                    id,
                    pts,
                    hot,
                    self.built_in_heights.get(&id).copied().unwrap_or(1.0),
                )
            }
        };
        let visible = visible.max(0.05);
        // The size is the drawn part's height in points of the recorded screen, whatever
        // its pixel density.
        let height_pts = cs.size;
        let k = height_pts / (pts.h * visible).max(1.0) * now.cursor_scale / uv.w;
        let size = Size::new(
            pts.w * k / self.capture.w.max(1.0),
            pts.h * k / self.capture.h.max(1.0),
        );
        let hs = |f: &Frame| {
            Point::new(
                (f.cursor_hotspot.x - uv.x) / uv.w,
                (f.cursor_hotspot.y - uv.y) / uv.h,
            )
        };
        let hotspot = hs(now);
        let ph = hs(prev);
        let previous_hotspot = Point::new(
            hotspot.x + (ph.x - hotspot.x) * m,
            hotspot.y + (ph.y - hotspot.y) * m,
        );
        let turns = cs.theme != CursorTheme::Dot;
        let rotation = if turns { now.cursor_rotation } else { 0.0 };
        let was_rotated = if turns { prev.cursor_rotation } else { 0.0 };
        // The whole cursor smears from a frame ago, its squeeze and tilt too.
        let was_scaled = prev.cursor_scale / now.cursor_scale.max(1e-6);
        Some(CursorDescription {
            image_id,
            hotspot,
            previous_hotspot,
            size,
            anchor: Point::new(hot.x / pts.w.max(1.0), hot.y / pts.h.max(1.0)),
            rotation,
            opacity: now.cursor_opacity,
            blur: now.cursor_blur * ky,
            previous_scale: 1.0 + (was_scaled - 1.0) * m,
            previous_rotation: rotation + (was_rotated - rotation) * m,
        })
    }

    fn describe_clicks(&self, s: f64, to_screen: &dyn Fn(f64, f64) -> Point) -> Vec<ClickMark> {
        if self.inputs.project.style.cursor.click_effect == ClickEffect::None {
            return Vec::new();
        }
        // The last three presses within a second, as the cursor shows them.
        let marks: Vec<ClickMark> = self
            .motion
            .cursor_downs
            .iter()
            .filter(|c| s >= c.t && s - c.t < 1.0)
            .map(|c| ClickMark {
                position: to_screen(c.x, c.y),
                age: s - c.t,
            })
            .collect();
        let skip = marks.len().saturating_sub(3);
        marks.into_iter().skip(skip).collect()
    }

    /// The mask in play at source time `s` (Screen Studio has one at a time): blur masks,
    /// each with its opacity, and the highlight with how much it dims. A sensitive-data mask
    /// fades in over the 0.2 s before it and a highlight over the 0.2 s after its start; both
    /// fade out over the 0.2 s after their end. Masks less than 0.4 s apart morph from one to
    /// the next instead.
    fn describe_masks(&self, s: f64, uv: Rect) -> (Vec<Rect>, Vec<f64>, Option<Rect>, f64) {
        let norm = |r: Rect| {
            Rect::new(
                (r.x - uv.x) / uv.w,
                (r.y - uv.y) / uv.h,
                r.w / uv.w,
                r.h / uv.h,
            )
        };
        let ease = |k: f64| {
            let k = clamp(k, 0.0, 1.0);
            k * k * (3.0 - 2.0 * k)
        };
        let mut masks: Vec<&Mask> = self.inputs.project.masks.iter().filter(|m| m.is_enabled).collect();
        masks.sort_by(|a, b| a.start.total_cmp(&b.start));
        let lead = |m: &Mask| if m.kind == MaskKind::Blur { MASK_FADE } else { 0.0 };

        // Morphing from the previous mask into this one.
        let morph = masks.windows(2).find_map(|w| {
            let (a, b) = (w[0], w[1]);
            let gap = b.start - a.end;
            let span = gap + if b.kind == MaskKind::Highlight { MASK_FADE } else { 0.0 };
            (a.kind == b.kind && (0.0..MASK_MORPH).contains(&gap) && s >= a.end && s < a.end + span)
                .then(|| {
                    let k = if span > 0.0 { ease((s - a.end) / span) } else { 1.0 };
                    (b, Rect::lerp(&a.rect, &b.rect, k), a.opacity + (b.opacity - a.opacity) * k)
                })
        });
        let (mask, rect, dim, opacity) = match morph {
            Some((m, rect, dim)) => (m, rect, dim, 1.0),
            None => {
                let Some(m) = masks
                    .iter()
                    .rev()
                    .find(|m| s >= m.start - lead(m) && s < m.end + MASK_FADE)
                else {
                    return (Vec::new(), Vec::new(), None, 0.0);
                };
                let fade_in = match m.kind {
                    MaskKind::Blur => ease((s - (m.start - MASK_FADE)) / MASK_FADE),
                    MaskKind::Highlight => ease((s - m.start) / MASK_FADE),
                };
                let fade_out = ease((m.end + MASK_FADE - s) / MASK_FADE);
                (*m, m.rect, m.opacity, fade_in.min(fade_out))
            }
        };
        match mask.kind {
            MaskKind::Blur => (vec![norm(rect)], vec![opacity], None, 0.0),
            MaskKind::Highlight => (
                Vec::new(),
                Vec::new(),
                Some(norm(rect)),
                opacity * clamp(dim, 0.0, 1.0),
            ),
        }
    }

    /// `loupe` is the loupe's centre and radius in output pixels; `screen_width` the unzoomed
    /// screen's width in stage pixels, which the camera's shadow is sized against.
    fn describe_camera(
        &self,
        s: f64,
        lay: &LayoutState,
        output: Size,
        now: &Frame,
        loupe: (Point, f64),
        screen_width: f64,
    ) -> Option<CameraDescription> {
        if !self.inputs.has_camera || lay.camera_opacity <= 0.01 {
            return None;
        }
        let style = &self.inputs.project.style;
        let cam = &style.camera;
        let frame = &style.frame;
        let r = scale_rect(lay.camera_rect, output.w, output.h);
        let mut opacity = lay.camera_opacity;
        // The camera gets out of the way of a loupe covering at least half of it.
        if now.loupe.amount > 0.01 && loupe_coverage(r, loupe.0, loupe.1) >= 0.5 {
            opacity *= 1.0 - now.loupe.amount;
        }
        let (kx, ky) = (output.w / self.stage.size.w, output.h / self.stage.size.h);
        let a = radians(frame.shadow_angle);
        let size = lay.camera_rect.w * self.stage.size.w / screen_width.max(1.0);
        let mut focus = if cam.face_tracking {
            self.faces.focus_at(s)
        } else {
            Point::new(0.5, 0.5)
        };
        if cam.mirror {
            focus.x = 1.0 - focus.x;
        }
        Some(CameraDescription {
            rect: r,
            corner_radius: lay.camera_roundness * output.h,
            opacity,
            mirror: cam.mirror,
            shadow: frame.shadow,
            shadow_blur: frame.shadow_blur * 8.0 * size * ky,
            shadow_offset: Point::new(
                a.cos() * frame.shadow_distance * kx,
                a.sin() * frame.shadow_distance * ky,
            ),
            cutout: lay.camera_cutout,
            cutout_softness: cam.cutout_softness,
            edge_inset: cam.cutout.edge_inset * ky,
            // The face found in the whole picture, as a point of the cropped part.
            focus: Point::new(
                clamp((focus.x - cam.crop.x) / cam.crop.w.max(1e-6), 0.0, 1.0),
                clamp((focus.y - cam.crop.y) / cam.crop.h.max(1e-6), 0.0, 1.0),
            ),
            lut_intensity: if cam.has_look { cam.lut_intensity } else { 0.0 },
            sharpen: cam.sharpen,
            crop: cam.crop,
        })
    }

    fn describe_overlays(&self, s: f64, output: Size, screen_opacity: f64) -> Vec<Overlay> {
        let (wo, ho) = (output.w, output.h);
        let short = wo.min(ho);
        let mut overlays = Vec::new();

        for o in &self.inputs.project.text_overlays {
            if !(o.start <= s && s < o.end) {
                continue;
            }
            let fade = ((s - o.start).min(o.end - s) / 0.2).min(1.0);
            overlays.push(Overlay {
                kind: OverlayKind::Text,
                text: o.text.clone(),
                center: Point::new(o.position.x * wo, o.position.y * ho),
                font_size: o.size * short,
                color: o.color,
                shows_background: o.shows_background,
                opacity: fade,
                words: Vec::new(),
                growth: CaptionGrowth::EntireLine,
                unit: 1.0,
                area: Rect::new(0.0, 0.0, wo, ho),
                anchor: Point::new(0.5, 0.5),
                keys: Vec::new(),
            });
        }

        if let Some(o) = self.caption_overlay(s, output) {
            overlays.push(o);
        }
        overlays.extend(self.keystroke_overlays(s, output, screen_opacity));
        overlays
    }

    /// Where the caption box sits: `position` with its height kept clear of the shortcut row.
    fn caption_anchor(&self) -> Point {
        let style = &self.inputs.project.style;
        let p = style.captions.position;
        if style.keystrokes.is_visible {
            Point::new(p.x, p.y.max(0.1))
        } else {
            p
        }
    }

    /// The caption line spoken at `s`: line by line, words appear as they are spoken (and
    /// fade or slide in); word by word, only the current word is shown.
    fn caption_overlay(&self, s: f64, output: Size) -> Option<Overlay> {
        let captions = &self.inputs.project.style.captions;
        if !captions.is_visible {
            return None;
        }
        let line = self
            .inputs
            .caption_lines
            .iter()
            .rev()
            .find(|l| l.start <= s)
            .filter(|l| s < l.end + CAPTION_OUT)?;
        let (wo, ho) = (output.w, output.h);
        let unit = ho / 1080.0;
        let word = |text: &str, opacity: f64, offset_x: f64, shown: bool| OverlayWord {
            text: text.to_string(),
            opacity,
            offset_y: 0.0,
            offset_x,
            shown,
        };
        let (words, growth) = if captions.reveal == CaptionReveal::Word {
            let current = line
                .words
                .iter()
                .rev()
                .find(|w| w.start <= s)
                .unwrap_or(&line.words[0]);
            (
                vec![word(&current.text, 1.0, 0.0, true)],
                CaptionGrowth::EntireLine,
            )
        } else {
            let words = line
                .words
                .iter()
                .map(|w| {
                    let age = s - w.start;
                    let shown = age >= 0.0;
                    let p = spring_progress(CAPTION_SPRING, age);
                    match captions.entrance {
                        CaptionEntrance::Appear => {
                            word(&w.text, if shown { 1.0 } else { 0.0 }, 0.0, shown)
                        }
                        CaptionEntrance::Fade => word(&w.text, 0.5 + 0.5 * p, 0.0, shown),
                        CaptionEntrance::Slide => {
                            word(&w.text, p, (1.0 - p) * CAPTION_SLIDE * unit, shown)
                        }
                    }
                })
                .collect();
            // Faded-in words are all on screen from the start, so the box covers the line.
            let growth = if captions.entrance == CaptionEntrance::Fade {
                CaptionGrowth::EntireLine
            } else {
                captions.growth
            };
            (words, growth)
        };
        let inset = wo.min(ho) * CAPTION_INSET;
        Some(Overlay {
            kind: OverlayKind::Caption,
            text: line.text(),
            center: Point::new(wo / 2.0, ho / 2.0),
            font_size: captions.size * wo.min(ho),
            color: match captions.theme {
                CaptionTheme::Dark => Color::WHITE,
                CaptionTheme::Light => Color::new(0.0, 0.0, 0.0, 1.0),
            },
            shows_background: true,
            // Springs in at its start and out after its end (Screen Studio's).
            opacity: clamp(
                spring_progress(CAPTION_SPRING, s - line.start)
                    * (1.0 - if s >= line.end { spring_progress(CAPTION_SPRING, s - line.end) } else { 0.0 }),
                0.0,
                1.0,
            ),
            words,
            growth,
            unit,
            area: Rect::new(inset, inset, wo - 2.0 * inset, ho - 2.0 * inset),
            anchor: self.caption_anchor(),
            keys: Vec::new(),
        })
    }

    /// The shortcut on screen at `s`, plus the one before it while they cross-fade. Hidden
    /// while the camera fills the frame.
    fn keystroke_overlays(&self, s: f64, output: Size, screen_opacity: f64) -> Vec<Overlay> {
        let style = &self.inputs.project.style;
        let ks = &style.keystrokes;
        if !ks.is_visible || screen_opacity <= 0.01 {
            return Vec::new();
        }
        let hidden = &self.inputs.project.hidden_shortcuts;
        let events: Vec<ShortcutEvent> = shortcut_events(&self.inputs.keys, ks.show_single_keys)
            .into_iter()
            .filter(|e| !hidden.contains(&shortcut_key(e)))
            .collect();
        // When each comes in: just before its first press, but not sooner than 0.8 s after
        // the one before started (Screen Studio's).
        let mut appears: Vec<f64> = Vec::with_capacity(events.len());
        for (i, e) in events.iter().enumerate() {
            let a = e.start - KEYS_LEAD;
            appears.push(if i > 0 { a.max(events[i - 1].start + KEYS_MIN_GAP) } else { a });
        }
        let Some(j) = appears.iter().rposition(|a| *a <= s) else {
            return Vec::new();
        };
        let (wo, ho) = (output.w, output.h);
        let height = ks.size * ho;
        let inset = wo.min(ho) * KEYS_INSET;
        let area = Rect::new(inset, inset, wo - 2.0 * inset, ho - 2.0 * inset);
        let anchor_y = if style.captions.is_visible {
            1.0 - self.caption_anchor().y
        } else {
            1.0
        };
        // Where each keycap's left edge is, as the row is laid out (centred, 0.1 apart).
        let lefts = |caps: &[KeyCap]| -> Vec<f64> {
            let gap = height * 0.1;
            let row: f64 = caps.iter().map(|c| c.width * height).sum::<f64>()
                + gap * caps.len().saturating_sub(1) as f64;
            let mut x = area.x + (area.w - row) * 0.5;
            caps.iter()
                .map(|c| {
                    let left = x;
                    x += c.width * height + gap;
                    left
                })
                .collect()
        };
        let same = |a: &KeyCap, b: &KeyCap| a.symbol == b.symbol && a.label == b.label;
        let current = events[j].keys();
        // The shortcut before, if it's still showing as this one comes in: the keycaps both
        // have stay on screen and slide over; its others fade.
        let before = (j > 0 && events[j - 1].last + KEYS_HOLD > appears[j]).then(|| events[j - 1].keys());
        let overlay = |caps: Vec<KeyCap>, e: &ShortcutEvent, appear: f64, until: f64, kept: &dyn Fn(usize) -> Option<f64>, hide: &dyn Fn(usize) -> bool| -> Option<Overlay> {
            let end = (e.last + KEYS_HOLD).min(until);
            if s >= end {
                return None;
            }
            let out = clamp((end - s) / KEYS_FADE, 0.0, 1.0);
            let keys = caps
                .into_iter()
                .enumerate()
                .map(|(i, cap)| {
                    let age = s - appear - i as f64 * KEYS_STAGGER;
                    let (opacity, offset_y, offset_x) = match kept(i) {
                        Some(dx) => (1.0, 0.0, dx * (1.0 - spring_progress(KEYS_SPRING, s - appear))),
                        None if hide(i) => (0.0, 0.0, 0.0),
                        None => (
                            clamp(age / KEYS_FADE, 0.0, 1.0),
                            (1.0 - spring_progress(KEYS_SPRING, age)) * KEYS_TRAVEL * height,
                            0.0,
                        ),
                    };
                    OverlayKey {
                        label: cap.label,
                        symbol: cap.symbol,
                        placement: cap.placement,
                        width: cap.width,
                        opacity,
                        offset_y,
                        offset_x,
                    }
                })
                .collect();
            Some(Overlay {
                kind: OverlayKind::Keystroke,
                text: e.label.clone(),
                center: Point::new(wo / 2.0, ho / 2.0),
                font_size: height,
                color: Color::WHITE,
                shows_background: true,
                opacity: out * screen_opacity,
                words: Vec::new(),
                growth: CaptionGrowth::EntireLine,
                unit: ho / 1080.0,
                area,
                anchor: Point::new(0.5, anchor_y),
                keys,
            })
        };
        let mut out = Vec::new();
        let (now_lefts, then_lefts) = (lefts(&current), before.as_deref().map(lefts).unwrap_or_default());
        // A keycap of this shortcut that the one before had too: where it was.
        let kept = |i: usize| {
            let b = before.as_ref()?;
            let k = b.iter().position(|c| same(c, &current[i]))?;
            Some(then_lefts[k] - now_lefts[i])
        };
        if let Some(b) = &before {
            let cut = appears[j] + KEYS_FADE;
            let shared = |k: usize| current.iter().any(|c| same(c, &b[k])) && s >= appears[j];
            if let Some(o) = overlay(b.clone(), &events[j - 1], appears[j - 1], cut, &|_| None, &shared) {
                out.push(o);
            }
        }
        if let Some(o) = overlay(current.clone(), &events[j], appears[j], f64::INFINITY, &kept, &|_| false) {
            out.push(o);
        }
        out
    }
}

/// A shortcut's key among hidden ones: its first press, in source milliseconds.
pub fn shortcut_key(e: &ShortcutEvent) -> i64 {
    (e.start * 1000.0).round() as i64
}

/// When a shortcut leaves the screen (s): this long after its last press.
pub const SHORTCUT_HOLD: f64 = KEYS_HOLD;

/// A shortcut shown on screen: one or more presses of the same keys.
#[derive(Debug, Clone, PartialEq)]
pub struct ShortcutEvent {
    /// The first press (s).
    pub start: f64,
    /// The last press (s).
    pub last: f64,
    pub label: String,
    pub modifiers: u32,
}

impl ShortcutEvent {
    /// The keycaps as Screen Studio draws them: the modifiers first (⇪ ⌘ ⌥ ⌃ ⇧), each its
    /// symbol over its word, then the key. A shifted digit's symbol shows alone (⇧! is "!"),
    /// and with other modifiers as its digit (⌘⇧! is ⌘⇧1).
    pub fn keys(&self) -> Vec<KeyCap> {
        const SHIFTED: [(&str, &str); 10] = [
            ("!", "1"),
            ("@", "2"),
            ("#", "3"),
            ("$", "4"),
            ("%", "5"),
            ("^", "6"),
            ("&", "7"),
            ("*", "8"),
            ("(", "9"),
            (")", "0"),
        ];
        let digit = SHIFTED.iter().find(|(s, _)| *s == self.label).map(|(_, d)| *d);
        let (modifiers, label) = match digit {
            Some(_) if self.modifiers == MOD_SHIFT => (0, self.label.as_str()),
            Some(d) if self.modifiers & MOD_SHIFT != 0 => (self.modifiers, d),
            _ => (self.modifiers, self.label.as_str()),
        };
        let cap = |symbol: &str, label: &str, placement, width| KeyCap {
            symbol: (!symbol.is_empty()).then(|| symbol.to_string()),
            label: label.to_string(),
            placement,
            width,
        };
        let mut keys: Vec<KeyCap> = [
            (MOD_CAPS, "⇪", "caps lock"),
            (MOD_COMMAND, "⌘", "command"),
            (MOD_OPTION, "⌥", "option"),
            (MOD_CONTROL, "⌃", "control"),
            (MOD_SHIFT, "⇧", "shift"),
        ]
        .iter()
        .filter(|(bit, ..)| modifiers & bit != 0)
        .map(|(_, symbol, word)| cap(symbol, word, KeyPlacement::BottomLeft, 1.33))
        .collect();
        keys.push(match label {
            "⎋" | "Esc" | "Escape" => cap("⎋", "esc", KeyPlacement::BottomLeft, 1.33),
            "⇥" | "Tab" => cap("⇥", "tab", KeyPlacement::BottomLeft, 1.33),
            // Screen Studio's: backspace (⌫) shows ⌦, forward delete ⌫.
            "⌫" | "Backspace" => cap("⌦", "delete", KeyPlacement::BottomLeft, 1.33),
            "⌦" | "Delete" => cap("⌫", "delete", KeyPlacement::BottomLeft, 1.33),
            "⏎" | "⌤" | "Enter" | "Return" => cap("", "⏎", KeyPlacement::Center, 1.33),
            "Space" | " " => cap("␣", "space", KeyPlacement::BottomCenter, 1.66),
            l if l.graphemes(true).count() == 1 => cap("", &l.to_uppercase(), KeyPlacement::Center, 1.0),
            l => cap("", l, KeyPlacement::Center, 1.0),
        });
        keys
    }
}

/// Keys that show on their own when single keys are off.
fn shows_alone(label: &str) -> bool {
    matches!(
        label,
        "§" | "⇪" | "CapsLock" | "⌫" | "⌦" | "Delete" | "←" | "→" | "↑" | "↓" | "↖" | "↘"
            | "Home" | "End" | "⇞" | "⇟" | "PgUp" | "PgDn" | "PageUp" | "PageDown"
    ) || label
        .strip_prefix('F')
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|n| (1..=24).contains(&n))
}

fn is_letter_or_digit(label: &str) -> bool {
    let mut chars = label.chars();
    chars.next().is_some_and(char::is_alphanumeric) && chars.next().is_none()
}

/// The shortcuts to show, as Screen Studio picks them: presses with a modifier (except
/// shifted characters while typing) and special keys; with `single_keys`, also other keys
/// pressed alone, except letters and digits typed in a run. The same shortcut pressed again
/// within 2 s stays on screen.
pub fn shortcut_events(keys: &[KeyPress], single_keys: bool) -> Vec<ShortcutEvent> {
    const TYPING_GAP: f64 = 1.0;
    const REPEAT_GAP: f64 = 2.0;
    let mut sorted: Vec<&KeyPress> = keys.iter().collect();
    sorted.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    let typed = |k: &KeyPress| k.modifiers == 0 && is_letter_or_digit(&k.label);
    let mut out: Vec<ShortcutEvent> = Vec::new();
    for (i, k) in sorted.iter().enumerate() {
        // Screen Studio's filter: anything with Shift held followed within a second by a key
        // without modifiers is typing (a capital letter), not a shortcut.
        let next = sorted.get(i + 1).filter(|n| n.t - k.t <= TYPING_GAP);
        if k.modifiers & MOD_SHIFT != 0 && next.is_some_and(|n| n.modifiers == 0) {
            continue;
        }
        if k.modifiers == 0 && !single_keys && !shows_alone(&k.label) {
            continue;
        }
        // With single keys on, two letters or digits typed within a second cancel out (so a
        // run of typing leaves at most its last one), as Screen Studio pairs them off.
        if single_keys
            && typed(k)
            && let Some(last) = out.last()
            && last.modifiers == 0
            && is_letter_or_digit(&last.label)
            && k.t - last.start <= TYPING_GAP
        {
            out.pop();
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.label == k.label
            && last.modifiers == k.modifiers
            && k.t - last.last <= REPEAT_GAP
        {
            last.last = k.t;
            continue;
        }
        out.push(ShortcutEvent {
            start: k.t,
            last: k.t,
            label: k.label.clone(),
            modifiers: k.modifiers,
        });
    }
    out
}

/// A clamped spring's progress from 0 to 1, `age` seconds after it starts (0 before).
fn spring_progress(spring: SpringParams, age: f64) -> f64 {
    if age <= 0.0 {
        return 0.0;
    }
    let SpringParams {
        stiffness: k,
        damping: c,
        mass: m,
    } = spring;
    let (mut x, mut v) = (0.0_f64, 0.0_f64);
    let h = 0.001_f64;
    let mut t = 0.0;
    while t < age {
        let step = h.min(age - t);
        v += (-(x - 1.0) * k - v * c) / m * step;
        x += v * step;
        t += step;
        // Clamped: it stops at the target instead of overshooting.
        if x >= 1.0 {
            return 1.0;
        }
        if t > 5.0 {
            break;
        }
    }
    x.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(t: f64, label: &str, modifiers: u32) -> KeyPress {
        KeyPress {
            t,
            label: label.into(),
            modifiers,
            repeat: false,
        }
    }

    #[test]
    fn shortcuts_are_picked_as_screen_studio_picks_them() {
        let keys = [
            key(0.0, "h", 0),
            key(0.2, "i", 0),
            key(1.0, "H", MOD_SHIFT),
            key(1.3, "i", 0),
            key(1.5, "j", 0),
            key(3.0, "K", MOD_COMMAND),
            key(4.0, "K", MOD_COMMAND),
            key(8.0, "←", 0),
            key(10.0, "⏎", 0),
            key(12.0, "x", 0),
        ];
        let off = shortcut_events(&keys, false);
        let labels: Vec<_> = off.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["K", "←"]);
        // ⌘K pressed twice within 2 s stays one shortcut.
        assert_eq!((off[0].start, off[0].last), (3.0, 4.0));
        let on = shortcut_events(&keys, true);
        let labels: Vec<_> = on.iter().map(|e| e.label.as_str()).collect();
        // Typed runs and a shifted capital are left out; a lone letter shows.
        assert_eq!(labels, ["K", "←", "⏎", "x"]);
        let caps = on[0].keys();
        assert_eq!(
            caps.iter().map(|c| (c.symbol.as_deref(), c.label.as_str(), c.width)).collect::<Vec<_>>(),
            [(Some("⌘"), "command", 1.33), (None, "K", 1.0)]
        );
        // A shifted digit's symbol on its own.
        let bang = ShortcutEvent { start: 0.0, last: 0.0, label: "!".into(), modifiers: MOD_SHIFT };
        assert_eq!(bang.keys().len(), 1);
    }

    #[test]
    fn clamped_spring_never_overshoots() {
        assert_eq!(spring_progress(CAPTION_SPRING, -1.0), 0.0);
        let mid = spring_progress(CAPTION_SPRING, 0.03);
        assert!(mid > 0.0 && mid < 1.0, "{mid}");
        assert_eq!(spring_progress(CAPTION_SPRING, 2.0), 1.0);
    }
}
