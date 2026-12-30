//! The project data model as far as motion needs it.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::geometry::{Point, Rect};
use crate::spring::SpringParams;
use crate::timeline::Clip;

/// How zooms behave.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomStyle {
    pub spring: SpringParams,
    /// Begin easing into a zoom [`LEAD_IN`](crate::motion::LEAD_IN) seconds early.
    pub start_early: bool,
    /// Cover the zoom area instead of fitting into it.
    pub avoid_empty_area: bool,
    pub auto_zoom: bool,
    pub motion_blur: f64,
}

impl Default for ZoomStyle {
    fn default() -> Self {
        Self {
            spring: SpringParams::STANDARD,
            start_early: false,
            avoid_empty_area: false,
            auto_zoom: true,
            motion_blur: 1.0,
        }
    }
}

/// How the cursor rotates with motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RotationMode {
    /// Lean with horizontal speed.
    #[default]
    Tilt,
    /// Turn toward the direction of travel.
    Follow,
}

/// How the cursor is drawn and animated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorStyle {
    pub is_visible: bool,
    pub smoothing: bool,
    pub spring: SpringParams,
    pub hide_when_idle: bool,
    /// Seconds without movement before an idle cursor hides.
    pub idle_delay: f64,
    /// Seconds before the end at which the cursor returns to its first position.
    pub loop_before_end: f64,
    /// Seconds before the last clip end at which cursor movement freezes.
    pub stop_movement_at_end: f64,
    pub shake_threshold: f64,
    /// Change the cursor's shape only around clicks, ignoring hover-only changes.
    pub optimize_cursor_changes: bool,
    pub rotation_mode: RotationMode,
    pub tilt_amount: f64,
    /// Constant rotation added to the cursor, in degrees.
    pub base_rotation: f64,
    /// Which cursor images to draw.
    pub theme: CursorTheme,
    /// Always draw the theme's pointer, even when a recorded image exists.
    pub always_pointer: bool,
    /// Visible cursor height in recording pixels.
    pub size: f64,
    /// Effect drawn at left clicks.
    pub click_effect: ClickEffect,
    /// Screen Studio's "Keep cursor in sync with hovers": the smoothed cursor reaches what
    /// lights up under the mouse before it lights up.
    pub sync_hovers: bool,
}

impl Default for CursorStyle {
    fn default() -> Self {
        Self {
            is_visible: true,
            smoothing: true,
            spring: SpringParams::STANDARD,
            hide_when_idle: false,
            idle_delay: 2.0,
            loop_before_end: 0.0,
            stop_movement_at_end: 0.0,
            shake_threshold: 500.0,
            optimize_cursor_changes: true,
            rotation_mode: RotationMode::Tilt,
            tilt_amount: 0.5,
            base_rotation: 0.0,
            theme: CursorTheme::Recorded,
            always_pointer: false,
            size: 48.0,
            click_effect: ClickEffect::None,
            sync_hovers: true,
        }
    }
}

/// Cursor image sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CursorTheme {
    /// The images recorded with the session.
    #[default]
    Recorded,
    Arrow,
    ArrowLight,
    Minimal,
    Dot,
    /// A whole drawn set standing in for the recorded cursors kind by kind (arrow, hand, text
    /// beam…), as Screen Studio's cursor sets do: dark with a white edge.
    Set,
    /// The same, light with a dark edge.
    SetLight,
}

/// Effect drawn at left clicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClickEffect {
    #[default]
    None,
    Ripple,
    Pulse,
}

/// How the screen's shadow is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShadowMode {
    #[default]
    Classic,
    Directional,
}

/// An RGBA colour with components 0…1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Color {
    /// Creates a colour.
    pub const fn new(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self { r, g, b, a }
    }
    /// Opaque white.
    pub const WHITE: Color = Color::new(1.0, 1.0, 1.0, 1.0);
}

/// The inset: a coloured plate just behind the screen, showing around its edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderStyle {
    pub is_visible: bool,
    /// Thickness in recording points.
    pub size: f64,
    /// RGB; alpha is ignored (see `opacity`).
    pub color: Color,
    pub opacity: f64,
    /// Where the screen sits on the plate, 0…1 each way (0.5, 0.5 = centred): the plate is
    /// shifted by `(1 − 2 × origin) × size`.
    pub origin: Point,
}

impl Default for BorderStyle {
    fn default() -> Self {
        Self {
            is_visible: false,
            size: 4.0,
            color: Color::new(136.0 / 255.0, 136.0 / 255.0, 136.0 / 255.0, 1.0),
            opacity: 0.25,
            origin: Point::new(0.5, 0.5),
        }
    }
}

/// How the screen recording is framed on the stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameStyle {
    /// Padding ratio.
    pub padding: f64,
    /// Screen corner radius in recording points.
    pub corner_radius: f64,
    /// Shadow strength 0…1.
    pub shadow: f64,
    pub shadow_blur: f64,
    pub shadow_distance: f64,
    /// Degrees.
    pub shadow_angle: f64,
    pub shadow_mode: ShadowMode,
    pub border: BorderStyle,
    /// Pixels cropped from every edge of the recording.
    pub inset: f64,
    /// The part of the recording shown, normalized to it (Screen Studio's crop): it takes
    /// the whole recording's place in the layout.
    pub crop: Rect,
    /// Output aspect ratio.
    pub aspect: AspectChoice,
}

impl Default for FrameStyle {
    fn default() -> Self {
        Self {
            padding: 0.1,
            corner_radius: 16.0,
            shadow: 0.3,
            shadow_blur: 20.0,
            shadow_distance: 25.0,
            shadow_angle: 45.0,
            shadow_mode: ShadowMode::Directional,
            border: BorderStyle::default(),
            inset: 0.0,
            crop: Rect::new(0.0, 0.0, 1.0, 1.0),
            aspect: AspectChoice::Auto,
        }
    }
}

/// Vertical placement of captions and keystroke labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverlayPosition {
    Top,
    Center,
    #[default]
    Bottom,
}

/// Whether captions reveal a whole line at once or word by word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionReveal {
    #[default]
    Line,
    Word,
}

/// How a caption's box grows as words appear (line by line only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionGrowth {
    /// "Full line": the box covers the whole line from the start.
    EntireLine,
    /// "Expanding": the box grows rightwards from the line's left edge.
    #[default]
    Left,
    /// "Centered": the box grows from the middle, re-centred as words appear.
    Center,
}

/// How caption words enter (line by line only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionEntrance {
    #[default]
    Appear,
    Fade,
    Slide,
}

/// Caption colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionTheme {
    #[default]
    Dark,
    Light,
}

/// How captions are shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptionStyle {
    pub is_visible: bool,
    /// Where the caption box sits in the stage inset by 10% of its shorter side, 0…1 on each
    /// axis: `(0.5, 1)` is the bottom, `(0.5, 0.5)` the centre.
    pub position: Point,
    /// Font size as a fraction of the output's shorter side.
    pub size: f64,
    pub reveal: CaptionReveal,
    pub growth: CaptionGrowth,
    pub entrance: CaptionEntrance,
    pub theme: CaptionTheme,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        // On, as Screen Studio's transcript is: captions show once there's a transcript.
        Self {
            is_visible: true,
            position: Point::new(0.5, 1.0),
            size: 0.05,
            reveal: CaptionReveal::Line,
            growth: CaptionGrowth::Left,
            entrance: CaptionEntrance::Appear,
            theme: CaptionTheme::Dark,
        }
    }
}

/// How pressed keys are shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeystrokeStyle {
    pub is_visible: bool,
    /// Also show single keys pressed without modifiers (letters, digits, ⏎…).
    pub show_single_keys: bool,
    /// Key height as a fraction of the output height.
    pub size: f64,
}

impl Default for KeystrokeStyle {
    fn default() -> Self {
        Self {
            is_visible: false,
            show_single_keys: false,
            size: 0.1,
        }
    }
}

/// All project styles together.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Style {
    pub zoom: ZoomStyle,
    pub cursor: CursorStyle,
    pub camera: CameraStyle,
    pub frame: FrameStyle,
    pub captions: CaptionStyle,
    pub keystrokes: KeystrokeStyle,
}

/// What a mask does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskKind {
    /// Blur the region.
    Blur,
    /// Dim everything except the region.
    Highlight,
}

/// A blur or highlight region over a range of source time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mask {
    pub start: f64,
    pub end: f64,
    pub kind: MaskKind,
    /// Normalized to the recording.
    pub rect: Rect,
    pub is_enabled: bool,
    /// How dark a highlight dims everything around it, 0…1.
    pub opacity: f64,
}

impl Mask {
    /// An enabled mask.
    pub fn new(start: f64, end: f64, kind: MaskKind, rect: Rect) -> Self {
        Self {
            start,
            end,
            kind,
            rect,
            is_enabled: true,
            opacity: 0.5,
        }
    }

    /// Whether `start <= s < end`.
    pub fn contains(&self, s: f64) -> bool {
        self.start <= s && s < self.end
    }
}

/// Free text shown over a range of source time.
#[derive(Debug, Clone, PartialEq)]
pub struct TextOverlay {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Normalized centre in the output.
    pub position: Point,
    /// Font size as a fraction of the output's shorter side.
    pub size: f64,
    pub color: Color,
    pub shows_background: bool,
}

/// Where a zoom points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ZoomMode {
    /// Pan between groups of pointer activity.
    #[default]
    FollowCursor,
    /// A fixed normalized point.
    Manual(Point),
}

/// How a zoom is presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Presentation {
    /// The whole screen zooms.
    #[default]
    Classic,
    /// A round magnifier.
    Loupe,
}

/// A zoom over a range of source time.
#[derive(Debug, Clone, PartialEq)]
pub struct ZoomRange {
    pub id: Uuid,
    pub start: f64,
    pub end: f64,
    pub scale: f64,
    pub mode: ZoomMode,
    pub is_enabled: bool,
    pub presentation: Presentation,
    pub loupe_radius: f64,
    pub is_instant: bool,
    /// Proposed by automatic editing rather than placed by the user.
    pub is_automatic: bool,
}

impl ZoomRange {
    /// A zoom with default settings and a fresh id.
    pub fn new(start: f64, end: f64) -> Self {
        Self {
            id: Uuid::new_v4(),
            start,
            end,
            scale: 2.0,
            mode: ZoomMode::FollowCursor,
            is_enabled: true,
            presentation: Presentation::Classic,
            loupe_radius: 0.35,
            is_instant: false,
            is_automatic: false,
        }
    }

    /// Whether `start <= s <= end`.
    pub fn contains(&self, s: f64) -> bool {
        self.start <= s && s <= self.end
    }
}

/// Camera overlay layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CameraLayout {
    Bubble,
    Fullscreen,
    Hidden,
    SideBySide,
    Cutout,
}

/// A camera layout over a range of source time.
///
/// Everything but the type, the enabled flag and the camera position comes from the project's
/// camera style, which every layout shares.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraLayoutRange {
    pub start: f64,
    pub end: f64,
    pub layout: CameraLayout,
    pub is_enabled: bool,
    /// Overlay position for this item; `None` = the style's.
    pub position: Option<Point>,
    /// Cut-out horizontal anchor for this item; `None` = the style's.
    pub cutout_x: Option<f64>,
}

impl CameraLayoutRange {
    /// An enabled layout range.
    pub fn new(start: f64, end: f64, layout: CameraLayout) -> Self {
        Self {
            start,
            end,
            layout,
            is_enabled: true,
            position: None,
            cutout_x: None,
        }
    }
}

/// The parts of a project the motion simulation reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Project {
    pub style: Style,
    pub clips: Vec<Clip>,
    pub zooms: Vec<ZoomRange>,
    pub camera_layouts: Vec<CameraLayoutRange>,
    pub masks: Vec<Mask>,
    pub text_overlays: Vec<TextOverlay>,
    /// Shortcuts not shown, by their first press (source ms; see [`shortcut_key`]).
    ///
    /// [`shortcut_key`]: crate::scene::shortcut_key
    pub hidden_shortcuts: std::collections::BTreeSet<i64>,
}

/// Output aspect-ratio choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AspectChoice {
    /// Follow the recording.
    #[default]
    Auto,
    Wide16x9,
    Vertical9x16,
    Square,
    Classic4x3,
    Portrait3x4,
    Portrait4x5,
}

impl AspectChoice {
    /// Width / height for the fixed choices; `None` for [`AspectChoice::Auto`].
    pub fn ratio(self) -> Option<f64> {
        match self {
            AspectChoice::Auto => None,
            AspectChoice::Wide16x9 => Some(16.0 / 9.0),
            AspectChoice::Vertical9x16 => Some(9.0 / 16.0),
            AspectChoice::Square => Some(1.0),
            AspectChoice::Classic4x3 => Some(4.0 / 3.0),
            AspectChoice::Portrait3x4 => Some(3.0 / 4.0),
            AspectChoice::Portrait4x5 => Some(4.0 / 5.0),
        }
    }
}

/// Shape of the camera overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CameraAspect {
    Wide16x9,
    Classic4x3,
    #[default]
    Square,
    Portrait3x4,
    Portrait9x16,
}

impl CameraAspect {
    /// Width / height.
    pub fn ratio(self) -> f64 {
        match self {
            CameraAspect::Wide16x9 => 16.0 / 9.0,
            CameraAspect::Classic4x3 => 4.0 / 3.0,
            CameraAspect::Square => 1.0,
            CameraAspect::Portrait3x4 => 3.0 / 4.0,
            CameraAspect::Portrait9x16 => 9.0 / 16.0,
        }
    }
}

/// How a side-by-side layout splits the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitDirection {
    /// Horizontal for landscape output, vertical otherwise.
    #[default]
    Auto,
    Horizontal,
    Vertical,
}

/// Side-by-side layout settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitStyle {
    /// Kept for older projects; the layout always splits along the output's longer side.
    pub direction: SplitDirection,
    /// The screen's share of the frame; `None` = automatic.
    pub screen_share: Option<f64>,
    /// Put the camera first (left / top).
    pub flip: bool,
    /// Inset both halves by the frame padding (with rounded camera corners) instead of filling
    /// the frame.
    pub padded: bool,
}

impl Default for SplitStyle {
    fn default() -> Self {
        Self {
            direction: SplitDirection::Auto,
            screen_share: None,
            flip: false,
            padded: false,
        }
    }
}

/// Cut-out layout settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CutoutStyle {
    /// Horizontal anchor (always bottom-aligned).
    pub x: f64,
    /// Size as a fraction of the frame's shorter side.
    pub size: f64,
    /// Scale while the screen is zoomed (1 = unchanged).
    pub zoomed_scale: f64,
    /// How far the matte edge is pulled in, in 1080p pixels.
    pub edge_inset: f64,
}

impl Default for CutoutStyle {
    fn default() -> Self {
        Self {
            x: 1.0,
            size: 0.5,
            zoomed_scale: 0.8,
            edge_inset: 0.0,
        }
    }
}

/// How the camera overlay is laid out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraStyle {
    pub is_visible: bool,
    /// Used where no layout range applies.
    pub default_layout: CameraLayout,
    /// Overlay position in its area, `(0, 0)` top-left … `(1, 1)` bottom-right.
    pub position: Point,
    pub aspect: CameraAspect,
    /// Overlay size as a fraction of the frame's shorter side.
    pub size: f64,
    /// Overlay scale while the screen is zoomed (1 = unchanged).
    pub zoomed_scale: f64,
    /// Corner radius / shorter side (0.5 = round).
    pub roundness: f64,
    pub split: SplitStyle,
    pub cutout: CutoutStyle,
    /// Hide the camera during silences at least this long (seconds); 0 = off.
    pub hide_during_silence: f64,
    pub mirror: bool,
    /// Keep the face framed using face samples.
    pub face_tracking: bool,
    pub cutout_softness: f64,
    /// A colour look or custom LUT is set.
    pub has_look: bool,
    pub lut_intensity: f64,
    pub sharpen: f64,
    /// The part of the webcam's picture shown, normalized to it (Screen Studio's camera crop).
    pub crop: Rect,
    /// How much later in the webcam's video to show (s), for lips in sync with the voice
    /// (Screen Studio's camera delay, ±0.2 s).
    pub delay: f64,
}

impl Default for CameraStyle {
    fn default() -> Self {
        Self {
            is_visible: true,
            default_layout: CameraLayout::Bubble,
            position: Point::new(1.0, 1.0),
            aspect: CameraAspect::Square,
            size: 0.5,
            zoomed_scale: 0.8,
            roundness: 0.15,
            split: SplitStyle::default(),
            cutout: CutoutStyle::default(),
            hide_during_silence: 0.0,
            mirror: false,
            face_tracking: false,
            cutout_softness: 0.2,
            has_look: false,
            lut_intensity: 1.0,
            sharpen: 0.0,
            crop: Rect::new(0.0, 0.0, 1.0, 1.0),
            delay: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented style defaults (plus `motion_blur`).
    #[test]
    fn scene_style_defaults() {
        let s = Style::default();
        assert_eq!(s.zoom.motion_blur, 1.0);

        let f = s.frame;
        assert_eq!(f.padding, 0.1);
        assert_eq!(f.corner_radius, 16.0);
        assert_eq!(f.shadow, 0.3);
        assert_eq!(f.shadow_mode, ShadowMode::Directional);
        assert_eq!(f.shadow_blur, 20.0);
        assert_eq!(f.shadow_distance, 25.0);
        assert_eq!(f.shadow_angle, 45.0);
        assert!(!f.border.is_visible);
        assert_eq!(f.border.size, 4.0);
        let grey = f64::from(0x88) / 255.0;
        assert_eq!(
            (f.border.color.r, f.border.color.g, f.border.color.b),
            (grey, grey, grey)
        );
        assert_eq!(f.border.opacity, 0.25);
        assert_eq!(f.inset, 0.0);
        assert_eq!(f.aspect, AspectChoice::Auto);

        let c = s.cursor;
        assert_eq!(c.theme, CursorTheme::Recorded);
        assert!(!c.always_pointer);
        assert_eq!(c.size, 48.0);
        assert_eq!(c.click_effect, ClickEffect::None);

        let cam = s.camera;
        assert!(!cam.mirror);
        assert!(!cam.face_tracking);
        assert_eq!((cam.size, cam.roundness, cam.zoomed_scale), (0.5, 0.15, 0.8));
        assert!(!cam.split.padded);
        assert_eq!((cam.cutout.zoomed_scale, cam.cutout.edge_inset), (0.8, 0.0));
        assert_eq!(cam.cutout_softness, 0.2);
        assert!(!cam.has_look);
        assert_eq!(cam.lut_intensity, 1.0);
        assert_eq!(cam.sharpen, 0.0);

        let cap = s.captions;
        assert!(cap.is_visible);
        assert_eq!(cap.position, Point::new(0.5, 1.0));
        assert_eq!(cap.size, 0.05);
        assert_eq!(cap.reveal, CaptionReveal::Line);
        assert_eq!(cap.growth, CaptionGrowth::Left);
        assert_eq!(cap.entrance, CaptionEntrance::Appear);
        assert_eq!(cap.theme, CaptionTheme::Dark);

        let k = s.keystrokes;
        assert!(!k.is_visible);
        assert!(!k.show_single_keys);
        assert_eq!(k.size, 0.1);
    }
}
