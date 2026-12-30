//! Records shared by several exports, and their conversions to and from the core model.

use screenshark_core as core;
use uuid::Uuid;

use crate::layout::CoreAspectChoice;

// MARK: - Geometry

#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(uniffi::Record, Clone, Copy)]
pub struct CorePoint {
    pub x: f64,
    pub y: f64,
}

#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreSize {
    pub w: f64,
    pub h: f64,
}

/// A closed time range `[lo, hi]` in seconds.
#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreRange {
    pub lo: f64,
    pub hi: f64,
}

impl From<CoreRect> for core::Rect {
    fn from(r: CoreRect) -> Self {
        core::Rect::new(r.x, r.y, r.w, r.h)
    }
}

impl From<core::Rect> for CoreRect {
    fn from(r: core::Rect) -> Self {
        CoreRect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }
    }
}

impl From<CorePoint> for core::Point {
    fn from(p: CorePoint) -> Self {
        core::Point::new(p.x, p.y)
    }
}

impl From<core::Point> for CorePoint {
    fn from(p: core::Point) -> Self {
        CorePoint { x: p.x, y: p.y }
    }
}

impl From<CoreSize> for core::Size {
    fn from(s: CoreSize) -> Self {
        core::Size::new(s.w, s.h)
    }
}

impl From<CoreRange> for core::TimeRange {
    fn from(r: CoreRange) -> Self {
        core::TimeRange::new(r.lo, r.hi)
    }
}

impl From<core::TimeRange> for CoreRange {
    fn from(r: core::TimeRange) -> Self {
        CoreRange { lo: r.lo, hi: r.hi }
    }
}

pub(crate) fn ranges_out(r: Vec<core::TimeRange>) -> Vec<CoreRange> {
    r.into_iter().map(Into::into).collect()
}

pub(crate) fn ranges_in(r: &[CoreRange]) -> Vec<core::TimeRange> {
    r.iter().map(|&r| r.into()).collect()
}

// MARK: - Input

#[derive(uniffi::Record)]
pub struct CoreMouseSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub cursor: i32,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreMouseButton {
    Left,
    Right,
    Other,
}

#[derive(uniffi::Record)]
pub struct CoreClick {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub button: CoreMouseButton,
    pub up_t: Option<f64>,
}

#[derive(uniffi::Record)]
pub struct CoreInput {
    pub mouse: Vec<CoreMouseSample>,
    pub clicks: Vec<CoreClick>,
    /// Key press times.
    pub keys: Vec<f64>,
}

impl From<&CoreClick> for core::Click {
    fn from(c: &CoreClick) -> Self {
        core::Click {
            t: c.t,
            x: c.x,
            y: c.y,
            button: match c.button {
                CoreMouseButton::Left => core::MouseButton::Left,
                CoreMouseButton::Right => core::MouseButton::Right,
                CoreMouseButton::Other => core::MouseButton::Other,
            },
            up_t: c.up_t,
        }
    }
}

impl From<&CoreInput> for core::RawInput {
    fn from(i: &CoreInput) -> Self {
        core::RawInput {
            mouse: i
                .mouse
                .iter()
                .map(|m| core::MouseSample {
                    t: m.t,
                    x: m.x,
                    y: m.y,
                    cursor: m.cursor,
                })
                .collect(),
            clicks: i.clicks.iter().map(Into::into).collect(),
            keys: i.keys.clone(),
            hovers: Vec::new(),
        }
    }
}

// MARK: - Clips

/// A clip; `id` is a UUID string. Clips returned with an id not among the inputs are new.
#[derive(uniffi::Record, Clone)]
pub struct CoreClip {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    pub volume: f64,
    pub system_volume: f64,
    pub hide_cursor: bool,
    pub disable_smoothing: bool,
}

impl From<&CoreClip> for core::Clip {
    fn from(c: &CoreClip) -> Self {
        let mut clip = core::Clip::new(c.start, c.end);
        clip.id = Uuid::parse_str(&c.id).unwrap_or_else(|_| Uuid::new_v4());
        clip.speed = c.speed;
        clip.volume = c.volume;
        clip.system_volume = c.system_volume;
        clip.hide_cursor = c.hide_cursor;
        clip.disable_smoothing = c.disable_smoothing;
        clip
    }
}

impl From<&core::Clip> for CoreClip {
    fn from(c: &core::Clip) -> Self {
        CoreClip {
            id: c.id.hyphenated().to_string().to_uppercase(),
            start: c.start,
            end: c.end,
            speed: c.speed,
            volume: c.volume,
            system_volume: c.system_volume,
            hide_cursor: c.hide_cursor,
            disable_smoothing: c.disable_smoothing,
        }
    }
}

pub(crate) fn clips_in(c: &[CoreClip]) -> Vec<core::Clip> {
    c.iter().map(Into::into).collect()
}

pub(crate) fn clips_out(c: &[core::Clip]) -> Vec<CoreClip> {
    c.iter().map(Into::into).collect()
}

// MARK: - Style

#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreSpring {
    pub stiffness: f64,
    pub damping: f64,
    pub mass: f64,
}

impl From<CoreSpring> for core::SpringParams {
    fn from(s: CoreSpring) -> Self {
        core::SpringParams {
            stiffness: s.stiffness,
            damping: s.damping,
            mass: s.mass,
        }
    }
}

#[derive(uniffi::Record)]
pub struct CoreZoomStyle {
    pub spring: CoreSpring,
    pub start_early: bool,
    pub avoid_empty_area: bool,
    pub motion_blur: f64,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreRotationMode {
    Tilt,
    Follow,
}

#[derive(uniffi::Record)]
pub struct CoreCursorStyle {
    pub is_visible: bool,
    pub smoothing: bool,
    pub spring: CoreSpring,
    pub hide_when_idle: bool,
    pub idle_delay: f64,
    pub loop_before_end: f64,
    pub stop_movement_at_end: f64,
    pub shake_threshold: f64,
    pub rotate_with_motion: bool,
    pub rotation_mode: CoreRotationMode,
    pub tilt_amount: f64,
    /// Degrees.
    pub base_rotation: f64,
    pub theme: CoreCursorTheme,
    pub always_pointer: bool,
    /// Visible cursor height in recording pixels.
    pub size: f64,
    pub click_effect: CoreClickEffect,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCursorTheme {
    Recorded,
    Arrow,
    ArrowLight,
    Minimal,
    Dot,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreClickEffect {
    None,
    Ripple,
    Pulse,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCameraAspect {
    Wide16x9,
    Classic4x3,
    Square,
    Portrait3x4,
    Portrait9x16,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreSplitDirection {
    Auto,
    Horizontal,
    Vertical,
}

#[derive(uniffi::Record)]
pub struct CoreCameraStyle {
    pub is_visible: bool,
    pub default_layout: CoreCameraLayout,
    pub position: CorePoint,
    pub aspect: CoreCameraAspect,
    pub size: f64,
    /// Unused: the overlay keeps a fixed distance from the edge.
    pub gap: f64,
    pub zoomed_scale: f64,
    pub roundness: f64,
    pub split_direction: CoreSplitDirection,
    pub split_screen_share: Option<f64>,
    pub split_flip: bool,
    pub split_padded: bool,
    pub cutout_x: f64,
    pub cutout_size: f64,
    pub hide_during_silence: f64,
    pub mirror: bool,
    /// Unused: the camera takes the frame's shadow.
    pub shadow: f64,
    pub face_tracking: bool,
    pub cutout_softness: f64,
    /// A colour look or custom LUT is set.
    pub has_look: bool,
    pub lut_intensity: f64,
    pub sharpen: f64,
}

impl From<&CoreCameraStyle> for core::CameraStyle {
    #[allow(clippy::field_reassign_with_default)] // nested defaults (split, cutout) keep their other fields
    fn from(c: &CoreCameraStyle) -> Self {
        let mut s = core::CameraStyle::default();
        s.is_visible = c.is_visible;
        s.default_layout = c.default_layout.into();
        s.position = c.position.into();
        s.aspect = match c.aspect {
            CoreCameraAspect::Wide16x9 => core::CameraAspect::Wide16x9,
            CoreCameraAspect::Classic4x3 => core::CameraAspect::Classic4x3,
            CoreCameraAspect::Square => core::CameraAspect::Square,
            CoreCameraAspect::Portrait3x4 => core::CameraAspect::Portrait3x4,
            CoreCameraAspect::Portrait9x16 => core::CameraAspect::Portrait9x16,
        };
        s.size = c.size;
        s.zoomed_scale = c.zoomed_scale;
        s.roundness = c.roundness;
        s.split.direction = match c.split_direction {
            CoreSplitDirection::Auto => core::SplitDirection::Auto,
            CoreSplitDirection::Horizontal => core::SplitDirection::Horizontal,
            CoreSplitDirection::Vertical => core::SplitDirection::Vertical,
        };
        s.split.screen_share = c.split_screen_share;
        s.split.flip = c.split_flip;
        s.split.padded = c.split_padded;
        s.cutout.x = c.cutout_x;
        s.cutout.size = c.cutout_size;
        s.hide_during_silence = c.hide_during_silence;
        s.mirror = c.mirror;
        s.face_tracking = c.face_tracking;
        s.cutout_softness = c.cutout_softness;
        s.has_look = c.has_look;
        s.lut_intensity = c.lut_intensity;
        s.sharpen = c.sharpen;
        s
    }
}

// MARK: - Timeline items

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreZoomMode {
    FollowCursor,
    Manual { point: CorePoint },
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CorePresentation {
    Classic,
    Loupe,
}

#[derive(uniffi::Record)]
pub struct CoreZoom {
    pub start: f64,
    pub end: f64,
    pub scale: f64,
    pub mode: CoreZoomMode,
    pub is_enabled: bool,
    pub presentation: CorePresentation,
    pub loupe_radius: f64,
    pub is_instant: bool,
}

impl From<&CoreZoom> for core::ZoomRange {
    fn from(z: &CoreZoom) -> Self {
        let mut zoom = core::ZoomRange::new(z.start, z.end);
        zoom.scale = z.scale;
        zoom.mode = match z.mode {
            CoreZoomMode::FollowCursor => core::ZoomMode::FollowCursor,
            CoreZoomMode::Manual { point } => core::ZoomMode::Manual(point.into()),
        };
        zoom.is_enabled = z.is_enabled;
        zoom.presentation = match z.presentation {
            CorePresentation::Classic => core::Presentation::Classic,
            CorePresentation::Loupe => core::Presentation::Loupe,
        };
        zoom.loupe_radius = z.loupe_radius;
        zoom.is_instant = z.is_instant;
        zoom
    }
}

impl From<&core::ZoomRange> for CoreZoom {
    fn from(z: &core::ZoomRange) -> Self {
        CoreZoom {
            start: z.start,
            end: z.end,
            scale: z.scale,
            mode: match z.mode {
                core::ZoomMode::FollowCursor => CoreZoomMode::FollowCursor,
                core::ZoomMode::Manual(p) => CoreZoomMode::Manual { point: p.into() },
            },
            is_enabled: z.is_enabled,
            presentation: match z.presentation {
                core::Presentation::Classic => CorePresentation::Classic,
                core::Presentation::Loupe => CorePresentation::Loupe,
            },
            loupe_radius: z.loupe_radius,
            is_instant: z.is_instant,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCameraLayout {
    Bubble,
    Fullscreen,
    Hidden,
    SideBySide,
    Cutout,
}

impl From<CoreCameraLayout> for core::CameraLayout {
    fn from(l: CoreCameraLayout) -> Self {
        match l {
            CoreCameraLayout::Bubble => core::CameraLayout::Bubble,
            CoreCameraLayout::Fullscreen => core::CameraLayout::Fullscreen,
            CoreCameraLayout::Hidden => core::CameraLayout::Hidden,
            CoreCameraLayout::SideBySide => core::CameraLayout::SideBySide,
            CoreCameraLayout::Cutout => core::CameraLayout::Cutout,
        }
    }
}

#[derive(uniffi::Record)]
pub struct CoreCameraLayoutRange {
    pub start: f64,
    pub end: f64,
    pub layout: CoreCameraLayout,
    pub is_enabled: bool,
}

// MARK: - Project

/// The parts of a project the core's simulations read.
#[derive(uniffi::Record)]
pub struct CoreProject {
    pub zoom_style: CoreZoomStyle,
    pub cursor_style: CoreCursorStyle,
    pub camera_style: CoreCameraStyle,
    pub clips: Vec<CoreClip>,
    pub zooms: Vec<CoreZoom>,
    pub camera_layouts: Vec<CoreCameraLayoutRange>,
    pub frame_style: CoreFrameStyle,
    pub caption_style: CoreCaptionStyle,
    pub keystroke_style: CoreKeystrokeStyle,
    pub masks: Vec<CoreMask>,
    pub texts: Vec<CoreTextOverlay>,
}

#[derive(uniffi::Record, Clone, Copy)]
pub struct CoreColor {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl From<CoreColor> for core::Color {
    fn from(c: CoreColor) -> Self {
        core::Color {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        }
    }
}

impl From<core::Color> for CoreColor {
    fn from(c: core::Color) -> Self {
        CoreColor {
            r: c.r,
            g: c.g,
            b: c.b,
            a: c.a,
        }
    }
}

#[derive(uniffi::Record)]
pub struct CoreFrameStyle {
    pub padding: f64,
    pub corner_radius: f64,
    pub shadow: f64,
    pub shadow_blur: f64,
    pub shadow_distance: f64,
    /// Degrees.
    pub shadow_angle: f64,
    pub shadow_directional: bool,
    pub border_visible: bool,
    pub border_size: f64,
    pub border_color: CoreColor,
    pub border_opacity: f64,
    pub inset: f64,
    pub aspect: CoreAspectChoice,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreOverlayPosition {
    Top,
    Center,
    Bottom,
}

impl From<CoreOverlayPosition> for core::OverlayPosition {
    fn from(p: CoreOverlayPosition) -> Self {
        match p {
            CoreOverlayPosition::Top => core::OverlayPosition::Top,
            CoreOverlayPosition::Center => core::OverlayPosition::Center,
            CoreOverlayPosition::Bottom => core::OverlayPosition::Bottom,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCaptionGrowth {
    EntireLine,
    Left,
    Center,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreCaptionEntrance {
    Appear,
    Fade,
    Slide,
}

#[derive(uniffi::Record)]
pub struct CoreCaptionStyle {
    pub is_visible: bool,
    pub position: CoreOverlayPosition,
    pub size: f64,
    /// Reveal word by word (else a line at a time).
    pub reveal_by_word: bool,
    pub growth: CoreCaptionGrowth,
    pub entrance: CoreCaptionEntrance,
    pub light_theme: bool,
}

#[derive(uniffi::Record)]
pub struct CoreKeystrokeStyle {
    pub is_visible: bool,
    pub only_shortcuts: bool,
    pub position: CoreOverlayPosition,
    pub size: f64,
}

#[derive(uniffi::Record)]
pub struct CoreMask {
    pub start: f64,
    pub end: f64,
    pub highlight: bool,
    pub rect: CoreRect,
    pub is_enabled: bool,
}

#[derive(uniffi::Record)]
pub struct CoreTextOverlay {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub position: CorePoint,
    pub size: f64,
    pub color: CoreColor,
    pub shows_background: bool,
}

impl From<&CoreProject> for core::Project {
    fn from(p: &CoreProject) -> Self {
        let mut project = core::Project::default();
        let zoom = &mut project.style.zoom;
        zoom.spring = p.zoom_style.spring.into();
        zoom.start_early = p.zoom_style.start_early;
        zoom.avoid_empty_area = p.zoom_style.avoid_empty_area;
        zoom.motion_blur = p.zoom_style.motion_blur;

        let c = &p.cursor_style;
        let cursor = &mut project.style.cursor;
        cursor.is_visible = c.is_visible;
        cursor.smoothing = c.smoothing;
        cursor.spring = c.spring.into();
        cursor.hide_when_idle = c.hide_when_idle;
        cursor.idle_delay = c.idle_delay;
        cursor.loop_before_end = c.loop_before_end;
        cursor.stop_movement_at_end = c.stop_movement_at_end;
        cursor.shake_threshold = c.shake_threshold;
        cursor.rotation_mode = match c.rotation_mode {
            CoreRotationMode::Tilt => core::RotationMode::Tilt,
            CoreRotationMode::Follow => core::RotationMode::Follow,
        };
        // Rotation is always on; the old switch turned off means no tilt.
        cursor.tilt_amount = if c.rotate_with_motion { c.tilt_amount } else { 0.0 };
        cursor.base_rotation = c.base_rotation;
        cursor.theme = match c.theme {
            CoreCursorTheme::Recorded => core::CursorTheme::Recorded,
            CoreCursorTheme::Arrow => core::CursorTheme::Arrow,
            CoreCursorTheme::ArrowLight => core::CursorTheme::ArrowLight,
            CoreCursorTheme::Minimal => core::CursorTheme::Minimal,
            CoreCursorTheme::Dot => core::CursorTheme::Dot,
        };
        cursor.always_pointer = c.always_pointer;
        cursor.size = c.size;
        cursor.click_effect = match c.click_effect {
            CoreClickEffect::None => core::ClickEffect::None,
            CoreClickEffect::Ripple => core::ClickEffect::Ripple,
            CoreClickEffect::Pulse => core::ClickEffect::Pulse,
        };

        project.style.camera = (&p.camera_style).into();
        project.clips = clips_in(&p.clips);
        project.zooms = p.zooms.iter().map(Into::into).collect();
        project.camera_layouts = p
            .camera_layouts
            .iter()
            .map(|l| core::CameraLayoutRange {
                start: l.start,
                end: l.end,
                layout: l.layout.into(),
                is_enabled: l.is_enabled,
                position: None,
                cutout_x: None,
            })
            .collect();

        let f = &p.frame_style;
        let frame = &mut project.style.frame;
        frame.padding = f.padding;
        frame.corner_radius = f.corner_radius;
        frame.shadow = f.shadow;
        frame.shadow_blur = f.shadow_blur;
        frame.shadow_distance = f.shadow_distance;
        frame.shadow_angle = f.shadow_angle;
        frame.shadow_mode = if f.shadow_directional {
            core::ShadowMode::Directional
        } else {
            core::ShadowMode::Classic
        };
        frame.border.is_visible = f.border_visible;
        frame.border.size = f.border_size;
        frame.border.color = f.border_color.into();
        frame.border.opacity = f.border_opacity;
        frame.inset = f.inset;
        frame.aspect = f.aspect.into();

        let c = &p.caption_style;
        let captions = &mut project.style.captions;
        captions.is_visible = c.is_visible;
        captions.position = match c.position {
            CoreOverlayPosition::Top => core::Point::new(0.5, 0.0),
            CoreOverlayPosition::Center => core::Point::new(0.5, 0.5),
            CoreOverlayPosition::Bottom => core::Point::new(0.5, 1.0),
        };
        captions.size = c.size;
        captions.reveal = if c.reveal_by_word {
            core::CaptionReveal::Word
        } else {
            core::CaptionReveal::Line
        };
        captions.growth = match c.growth {
            CoreCaptionGrowth::EntireLine => core::CaptionGrowth::EntireLine,
            CoreCaptionGrowth::Left => core::CaptionGrowth::Left,
            CoreCaptionGrowth::Center => core::CaptionGrowth::Center,
        };
        captions.entrance = match c.entrance {
            CoreCaptionEntrance::Appear => core::CaptionEntrance::Appear,
            CoreCaptionEntrance::Fade => core::CaptionEntrance::Fade,
            CoreCaptionEntrance::Slide => core::CaptionEntrance::Slide,
        };
        captions.theme = if c.light_theme {
            core::CaptionTheme::Light
        } else {
            core::CaptionTheme::Dark
        };

        let k = &p.keystroke_style;
        let keys = &mut project.style.keystrokes;
        keys.is_visible = k.is_visible;
        // The Swift app's text badge has no single-key or size setting of its own here.
        keys.show_single_keys = !k.only_shortcuts;

        project.masks = p
            .masks
            .iter()
            .map(|m| core::Mask {
                start: m.start,
                end: m.end,
                kind: if m.highlight {
                    core::MaskKind::Highlight
                } else {
                    core::MaskKind::Blur
                },
                rect: m.rect.into(),
                is_enabled: m.is_enabled,
                opacity: 0.5,
            })
            .collect();
        project.text_overlays = p
            .texts
            .iter()
            .map(|t| core::TextOverlay {
                start: t.start,
                end: t.end,
                text: t.text.clone(),
                position: t.position.into(),
                size: t.size,
                color: t.color.into(),
                shows_background: t.shows_background,
            })
            .collect();
        project
    }
}
