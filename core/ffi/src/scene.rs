//! Scene: the per-frame description a renderer draws.

use screenshark_core as core;

use crate::captions::{CoreCaptionLine, CoreTimedText};
use crate::layout::CoreFaceSample;
use crate::types::*;

#[derive(uniffi::Record)]
pub struct CoreKeyPress {
    pub t: f64,
    pub label: String,
    /// Bits: command 1, option 2, control 4, shift 8, function 16.
    pub modifiers: u32,
}

#[derive(uniffi::Record)]
pub struct CoreCursorImage {
    pub id: i32,
    pub hotspot: CorePoint,
    pub size: CoreSize,
    pub visible_height: Option<f64>,
}

#[derive(uniffi::Record)]
pub struct CoreBuiltInCursor {
    pub id: i32,
    pub visible_height: f64,
}

#[derive(uniffi::Record)]
pub struct CoreDeviceFrame {
    pub width: f64,
    pub height: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub screen_radius: f64,
    pub body_radius: f64,
}

#[derive(uniffi::Record)]
pub struct CoreSceneInputs {
    pub duration: f64,
    pub capture_size: CoreSize,
    pub point_scale: f64,
    pub screen_pixel_size: CoreSize,
    pub mouse: Vec<CoreMouseSample>,
    pub clicks: Vec<CoreClick>,
    pub keys: Vec<CoreKeyPress>,
    pub cursor_images: Vec<CoreCursorImage>,
    pub built_in_cursors: Vec<CoreBuiltInCursor>,
    pub project: CoreProject,
    pub caption_lines: Vec<CoreCaptionLine>,
    pub has_camera: bool,
    pub faces: Vec<CoreFaceSample>,
    pub silences: Vec<CoreRange>,
    pub device: Option<CoreDeviceFrame>,
}

#[derive(uniffi::Record)]
pub struct CoreCursorDescription {
    pub image_id: i32,
    pub hotspot: CorePoint,
    pub previous_hotspot: CorePoint,
    pub size: CoreSize,
    pub anchor: CorePoint,
    pub rotation: f64,
    pub opacity: f64,
}

#[derive(uniffi::Record)]
pub struct CoreClickMark {
    pub position: CorePoint,
    pub age: f64,
}

#[derive(uniffi::Record)]
pub struct CoreCameraDescription {
    pub rect: CoreRect,
    pub corner_radius: f64,
    pub opacity: f64,
    pub mirror: bool,
    pub shadow: f64,
    pub cutout: f64,
    pub cutout_softness: f64,
    pub focus: CorePoint,
    pub lut_intensity: f64,
    pub sharpen: f64,
}

#[derive(uniffi::Enum, Clone, Copy)]
pub enum CoreOverlayKind {
    Text,
    Caption,
    Keystroke,
}

#[derive(uniffi::Record)]
pub struct CoreOverlayWord {
    pub text: String,
    pub opacity: f64,
    pub offset_y: f64,
    pub shown: bool,
}

#[derive(uniffi::Record)]
pub struct CoreOverlay {
    pub kind: CoreOverlayKind,
    pub text: String,
    pub center: CorePoint,
    pub font_size: f64,
    pub color: CoreColor,
    pub shows_background: bool,
    pub opacity: f64,
    pub words: Vec<CoreOverlayWord>,
    pub growth: CoreCaptionGrowth,
    pub unit: f64,
}

#[derive(uniffi::Record)]
pub struct CoreFrameDescription {
    pub screen_rect: CoreRect,
    pub previous_screen_rect: CoreRect,
    pub background_rect: CoreRect,
    pub previous_background_rect: CoreRect,
    pub background_blur_mix: f64,
    pub corner_radius: f64,
    pub screen_opacity: f64,
    pub shadow_opacity: f64,
    pub shadow_blur: f64,
    pub shadow_offset: CorePoint,
    pub shadow_directional: bool,
    pub border_width: f64,
    pub border_color: CoreColor,
    pub screen_uv: CoreRect,
    pub clicks: Vec<CoreClickMark>,
    pub blur_masks: Vec<CoreRect>,
    pub highlight: Option<CoreRect>,
    pub highlight_opacity: f64,
    pub loupe_center: CorePoint,
    pub loupe_radius: f64,
    pub loupe_magnification: f64,
    pub loupe_amount: f64,
    pub device_insets: Option<CoreRect>,
    pub device_radius: f64,
    pub cursor: Option<CoreCursorDescription>,
    pub camera: Option<CoreCameraDescription>,
    pub overlays: Vec<CoreOverlay>,
}

/// A project prepared for rendering: motion and layout are simulated once, at construction.
#[derive(uniffi::Object)]
pub struct CoreScene {
    inner: core::scene::Scene,
}

fn size(s: core::Size) -> CoreSize {
    CoreSize { w: s.w, h: s.h }
}

impl CoreScene {
    pub(crate) fn inner(&self) -> &core::scene::Scene {
        &self.inner
    }
}

#[uniffi::export]
impl CoreScene {
    #[uniffi::constructor]
    pub fn new(inputs: CoreSceneInputs) -> Self {
        let i = inputs;
        let line = |l: &CoreCaptionLine| core::CaptionLine {
            start: l.start,
            end: l.end,
            words: l
                .words
                .iter()
                .map(|w: &CoreTimedText| core::captions::LineWord {
                    start: w.start,
                    end: w.end,
                    text: w.text.clone(),
                })
                .collect(),
        };
        let scene_inputs = core::scene::SceneInputs {
            recording: core::scene::Recording {
                duration: i.duration,
                capture_size: i.capture_size.into(),
                point_scale: i.point_scale,
                screen_pixel_size: i.screen_pixel_size.into(),
            },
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
            keys: i
                .keys
                .iter()
                .map(|k| core::scene::KeyPress {
                    t: k.t,
                    label: k.label.clone(),
                    modifiers: k.modifiers,
                    repeat: false,
                })
                .collect(),
            cursor_images: i
                .cursor_images
                .iter()
                .map(|c| core::scene::CursorImage {
                    id: c.id,
                    hotspot: c.hotspot.into(),
                    size: c.size.into(),
                    visible_height: c.visible_height,
                    kind: None,
                })
                .collect(),
            built_in_visible_heights: i
                .built_in_cursors
                .iter()
                .map(|c| (c.id, c.visible_height))
                .collect(),
            project: (&i.project).into(),
            caption_lines: i.caption_lines.iter().map(line).collect(),
            has_camera: i.has_camera,
            faces: i
                .faces
                .iter()
                .map(|f| core::FaceSample {
                    t: f.t,
                    position: core::Point::new(f.x, f.y),
                })
                .collect(),
            silences: ranges_in(&i.silences),
            device: i.device.as_ref().map(|d| core::scene::DeviceFrame {
                width: d.width,
                height: d.height,
                screen_x: d.screen_x,
                screen_y: d.screen_y,
                screen_width: d.screen_width,
                screen_height: d.screen_height,
                screen_radius: d.screen_radius,
                body_radius: d.body_radius,
            }),
            camera_aspect: None,
            hovers: Vec::new(),
        };
        CoreScene {
            inner: core::scene::Scene::new(scene_inputs),
        }
    }

    /// Stage size `(W, H)`.
    pub fn stage_size(&self) -> CoreSize {
        size(self.inner.stage_size())
    }

    /// The frame at output time `t` for an output of `output` pixels.
    pub fn describe(&self, t: f64, output: CoreSize) -> CoreFrameDescription {
        let d = self.inner.describe(t, output.into());
        CoreFrameDescription {
            screen_rect: d.screen_rect.into(),
            previous_screen_rect: d.previous_screen_rect.into(),
            background_rect: d.background_rect.into(),
            previous_background_rect: d.previous_background_rect.into(),
            background_blur_mix: d.background_blur_mix,
            corner_radius: d.corner_radius,
            screen_opacity: d.screen_opacity,
            shadow_opacity: d.shadow_opacity,
            shadow_blur: d.shadow_blur,
            shadow_offset: d.shadow_offset.into(),
            shadow_directional: d.shadow_directional,
            border_width: d.border_width,
            border_color: d.border_color.into(),
            screen_uv: d.screen_uv.into(),
            clicks: d
                .clicks
                .iter()
                .map(|c| CoreClickMark {
                    position: c.position.into(),
                    age: c.age,
                })
                .collect(),
            blur_masks: d.blur_masks.iter().map(|&r| r.into()).collect(),
            highlight: d.highlight.map(Into::into),
            highlight_opacity: d.highlight_opacity,
            loupe_center: d.loupe_center.into(),
            loupe_radius: d.loupe_radius,
            loupe_magnification: d.loupe_magnification,
            loupe_amount: d.loupe_amount,
            device_insets: d.device_insets.map(Into::into),
            device_radius: d.device_radius,
            cursor: d.cursor.map(|c| CoreCursorDescription {
                image_id: c.image_id,
                hotspot: c.hotspot.into(),
                previous_hotspot: c.previous_hotspot.into(),
                size: size(c.size),
                anchor: c.anchor.into(),
                rotation: c.rotation,
                opacity: c.opacity,
            }),
            camera: d.camera.map(|c| CoreCameraDescription {
                rect: c.rect.into(),
                corner_radius: c.corner_radius,
                opacity: c.opacity,
                mirror: c.mirror,
                shadow: c.shadow,
                cutout: c.cutout,
                cutout_softness: c.cutout_softness,
                focus: c.focus.into(),
                lut_intensity: c.lut_intensity,
                sharpen: c.sharpen,
            }),
            overlays: d
                .overlays
                .into_iter()
                .map(|o| CoreOverlay {
                    kind: match o.kind {
                        core::scene::OverlayKind::Text => CoreOverlayKind::Text,
                        core::scene::OverlayKind::Caption => CoreOverlayKind::Caption,
                        core::scene::OverlayKind::Keystroke => CoreOverlayKind::Keystroke,
                    },
                    text: o.text,
                    center: o.center.into(),
                    font_size: o.font_size,
                    color: o.color.into(),
                    shows_background: o.shows_background,
                    opacity: o.opacity,
                    words: o
                        .words
                        .into_iter()
                        .map(|w| CoreOverlayWord {
                            text: w.text,
                            opacity: w.opacity,
                            offset_y: w.offset_y,
                            shown: w.shown,
                        })
                        .collect(),
                    growth: match o.growth {
                        core::CaptionGrowth::EntireLine => CoreCaptionGrowth::EntireLine,
                        core::CaptionGrowth::Left => CoreCaptionGrowth::Left,
                        core::CaptionGrowth::Center => CoreCaptionGrowth::Center,
                    },
                    unit: o.unit,
                })
                .collect(),
        }
    }
}
