//! Core engine of ScreenShark: project model, pointer processing, the motion
//! simulation that decides where the screen, cursor and loupe are on every output frame,
//! camera layout, automatic edits, captions, the per-frame scene description, GIF export,
//! click sounds, and project packages on disk.

#![forbid(unsafe_code)]

pub mod auto_edits;
pub mod captions;
pub mod click_sounds;
pub mod color_science;
pub mod devices;
pub mod editor;
pub mod geometry;
pub mod gif;
pub mod layout;
pub mod model;
pub mod motion;
pub mod package;
pub mod pointer;
pub mod rotation;
pub mod scene;
pub mod spring;
pub mod timeline;

pub use auto_edits::AutoZoomOptions;
pub use captions::{CaptionLine, CaptionSegment, LineWord, RecognizedWord, TranscriptWord};
pub use geometry::{Point, Rect, Size, StageGeometry};
pub use layout::{FaceSample, FaceTrack, LayoutState};
pub use model::{
    AspectChoice, BorderStyle, CameraAspect, CameraLayout, CameraLayoutRange, CameraStyle,
    CaptionEntrance, CaptionGrowth, CaptionReveal, CaptionStyle, CaptionTheme, ClickEffect, Color,
    CursorStyle, CursorTheme, CutoutStyle, FrameStyle, KeystrokeStyle, Mask, MaskKind,
    OverlayPosition, Presentation, Project, RotationMode, ShadowMode, SplitDirection, SplitStyle,
    Style, TextOverlay, ZoomMode, ZoomRange, ZoomStyle,
};
pub use motion::{Frame, Loupe, Motion, holding_zoom};
pub use package::{PackageError, ProjectPackage};
pub use pointer::{
    Click, EventKind, MouseButton, MouseSample, PointerEvent, PointerEvents, RawInput, ZoomGroup,
};
pub use rotation::{Keyframe, RotationTrack, TimedPoint};
pub use scene::{
    CameraDescription, ClickMark, CursorDescription, CursorImage, DeviceFrame, FrameDescription,
    KeyPress, Overlay, OverlayKey, OverlayKind, OverlayWord, Recording, Scene, SceneInputs,
    ShortcutEvent, shortcut_events,
};
pub use spring::{
    AnimatedScalar, FixedStepSpring, Lerp, SampledTrack, SpringConfig, SpringParams, Viewport,
};
pub use timeline::{Clip, Segment, TimeRange, Timeline};
