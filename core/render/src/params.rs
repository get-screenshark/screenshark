//! Per-frame uniform values, laid out to match `Params` in `compositor.wgsl`.

use bytemuck::{Pod, Zeroable};
use screenshark_core::{ClickEffect, FrameDescription, Point, Rect};

use crate::shift;

/// What the compositor currently has bound, for the feature switches.
pub(crate) struct Inputs {
    pub has_screen: bool,
    pub has_cursor: bool,
    pub camera_size: Option<(u32, u32)>,
    pub lut_size: Option<u32>,
    pub has_overlay: bool,
    pub silhouette_width: Option<u32>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct Params {
    output: [f32; 4],
    screen_rect: [f32; 4],
    previous_screen_rect: [f32; 4],
    background_rect: [f32; 4],
    previous_background_rect: [f32; 4],
    screen_style: [f32; 4],
    shadow: [f32; 4],
    border_color: [f32; 4],
    inset: [f32; 4],
    screen_uv: [f32; 4],
    highlight: [f32; 4],
    effects: [f32; 4],
    blur_masks: [[f32; 4]; 4],
    clicks: [[f32; 4]; 3],
    loupe: [f32; 4],
    flags: [f32; 4],
    device_insets: [f32; 4],
    cursor_hot: [f32; 4],
    cursor_shape: [f32; 4],
    cursor_misc: [f32; 4],
    camera_rect: [f32; 4],
    camera_a: [f32; 4],
    camera_b: [f32; 4],
    camera_c: [f32; 4],
    camera_d: [f32; 4],
    camera_e: [f32; 4],
    /// Each blur mask's opacity.
    mask_opacity: [f32; 4],
    /// The masks' corner radius (output pixels), unused ×3.
    mask_style: [f32; 4],
    /// The part of the camera image shown (normalized x, y, w, h).
    camera_crop: [f32; 4],
    /// The cursor a frame earlier: size as a multiple of now's, rotation; unused ×2.
    cursor_prev: [f32; 4],
}

fn rect(r: Rect) -> [f32; 4] {
    [r.x as f32, r.y as f32, r.w as f32, r.h as f32]
}

fn flag(b: bool) -> f32 {
    if b { 1.0 } else { 0.0 }
}

/// Number of motion-blur samples for a frame.
pub fn motion_samples(d: &FrameDescription) -> u32 {
    let mut travel = shift(d.screen_rect, d.previous_screen_rect)
        .max(shift(d.background_rect, d.previous_background_rect));
    if let Some(c) = &d.cursor {
        let moved = ((c.hotspot.x - c.previous_hotspot.x) * d.screen_rect.w)
            .hypot((c.hotspot.y - c.previous_hotspot.y) * d.screen_rect.h);
        // How far its far corner goes as it squeezes and tilts.
        let reach = (c.size.w * d.screen_rect.w).hypot(c.size.h * d.screen_rect.h);
        let turned = reach
            * ((c.previous_scale - 1.0).abs() + (c.rotation - c.previous_rotation).abs());
        travel = travel.max(moved).max(turned);
    }
    if travel < 1.0 {
        1
    } else {
        ((travel / 2.5).trunc() as u32 + 2).min(24)
    }
}

/// How the camera image is scaled to fill its rect.
pub fn camera_fill_scale(rect: Rect, image: Option<(u32, u32)>) -> Point {
    let (cw, ch) = image.map_or((16.0, 9.0), |(w, h)| (f64::from(w), f64::from(h)));
    let ra = rect.w / rect.h.max(1.0);
    let sa = cw / ch.max(1.0);
    if ra > sa {
        Point::new(1.0, sa / ra)
    } else {
        Point::new(ra / sa, 1.0)
    }
}

impl Params {
    pub(crate) fn new(
        inputs: Inputs,
        d: &FrameDescription,
        click_effect: ClickEffect,
        width: u32,
        height: u32,
    ) -> Self {
        let samples = motion_samples(d);
        let single = samples == 1;
        let previous_screen = if single {
            d.screen_rect
        } else {
            d.previous_screen_rect
        };
        let previous_background = if single {
            d.background_rect
        } else {
            d.previous_background_rect
        };

        let mut blur_masks = [[0.0; 4]; 4];
        let mask_count = d.blur_masks.len().min(4);
        for (slot, m) in blur_masks.iter_mut().zip(&d.blur_masks) {
            *slot = rect(*m);
        }
        let effect = match click_effect {
            ClickEffect::None => 0.0,
            ClickEffect::Ripple => 1.0,
            ClickEffect::Pulse => 2.0,
        };
        let click_count = if effect > 0.0 {
            d.clicks.len().min(3)
        } else {
            0
        };
        let mut clicks = [[0.0; 4]; 3];
        for (slot, c) in clicks.iter_mut().zip(&d.clicks) {
            *slot = [c.position.x as f32, c.position.y as f32, c.age as f32, 0.0];
        }
        let highlight_opacity = if d.highlight.is_some() {
            d.highlight_opacity
        } else {
            0.0
        };

        let device_on = d.device_insets.is_some() && inputs.silhouette_width.is_some();
        let (cursor_hot, cursor_shape, cursor_misc, cursor_prev) = match (&d.cursor, inputs.has_cursor) {
            (Some(c), true) => {
                let (prev, prev_scale, prev_rotation) = if single {
                    (c.hotspot, 1.0, c.rotation)
                } else {
                    (c.previous_hotspot, c.previous_scale, c.previous_rotation)
                };
                (
                    [
                        c.hotspot.x as f32,
                        c.hotspot.y as f32,
                        prev.x as f32,
                        prev.y as f32,
                    ],
                    [
                        c.size.w as f32,
                        c.size.h as f32,
                        c.anchor.x as f32,
                        c.anchor.y as f32,
                    ],
                    [c.rotation as f32, c.opacity as f32, 1.0, c.blur as f32],
                    [prev_scale as f32, prev_rotation as f32, 0.0, 0.0],
                )
            }
            _ => ([0.0; 4], [0.0; 4], [0.0; 4], [1.0, 0.0, 0.0, 0.0]),
        };

        let mut camera = ([0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4]);
        if let (Some(c), Some((cw, ch))) = (&d.camera, inputs.camera_size) {
            // The crop is the picture the camera fills its rect with.
            let cropped = (
                (f64::from(cw) * c.crop.w).round().max(1.0) as u32,
                (f64::from(ch) * c.crop.h).round().max(1.0) as u32,
            );
            let scale = camera_fill_scale(c.rect, Some(cropped));
            let lut_intensity = if inputs.lut_size.is_some() {
                c.lut_intensity
            } else {
                0.0
            };
            camera = (
                rect(c.rect),
                [
                    c.corner_radius as f32,
                    c.opacity as f32,
                    flag(c.mirror),
                    c.shadow as f32,
                ],
                [
                    c.cutout as f32,
                    c.cutout_softness as f32,
                    lut_intensity as f32,
                    c.sharpen as f32,
                ],
                [
                    c.focus.x as f32,
                    c.focus.y as f32,
                    scale.x as f32,
                    scale.y as f32,
                ],
                [
                    cw as f32,
                    ch as f32,
                    inputs.lut_size.unwrap_or(1) as f32,
                    1.0,
                ],
                [
                    c.shadow_offset.x as f32,
                    c.shadow_offset.y as f32,
                    c.shadow_blur as f32,
                    c.edge_inset as f32,
                ],
            );
        }

        Params {
            output: [
                width as f32,
                height as f32,
                samples as f32,
                d.background_blur_mix as f32,
            ],
            screen_rect: rect(d.screen_rect),
            previous_screen_rect: rect(previous_screen),
            background_rect: rect(d.background_rect),
            previous_background_rect: rect(previous_background),
            screen_style: [
                d.corner_radius as f32,
                if inputs.has_screen {
                    d.screen_opacity as f32
                } else {
                    0.0
                },
                d.shadow_opacity as f32,
                d.shadow_blur as f32,
            ],
            shadow: [
                d.shadow_offset.x as f32,
                d.shadow_offset.y as f32,
                flag(d.shadow_directional),
                d.border_width as f32,
            ],
            border_color: [
                d.border_color.r as f32,
                d.border_color.g as f32,
                d.border_color.b as f32,
                d.border_color.a as f32,
            ],
            inset: [
                d.border_offset.x as f32,
                d.border_offset.y as f32,
                d.shadow_direction.x as f32,
                d.shadow_direction.y as f32,
            ],
            screen_uv: rect(d.screen_uv),
            highlight: d.highlight.map_or([0.0; 4], rect),
            effects: [
                highlight_opacity as f32,
                mask_count as f32,
                effect,
                click_count as f32,
            ],
            blur_masks,
            clicks,
            mask_opacity: {
                let mut o = [0.0; 4];
                for (slot, v) in o.iter_mut().zip(&d.blur_opacity) {
                    *slot = *v as f32;
                }
                o
            },
            mask_style: [d.mask_radius as f32, 0.0, 0.0, 0.0],
            camera_crop: d.camera.as_ref().map_or([0.0, 0.0, 1.0, 1.0], |c| rect(c.crop)),
            loupe: [
                d.loupe_center.x as f32,
                d.loupe_center.y as f32,
                d.loupe_radius as f32,
                d.loupe_magnification as f32,
            ],
            flags: [
                d.loupe_amount as f32,
                flag(device_on),
                inputs.silhouette_width.unwrap_or(1) as f32,
                flag(inputs.has_overlay),
            ],
            device_insets: d.device_insets.map_or([0.0; 4], rect),
            cursor_hot,
            cursor_shape,
            cursor_misc,
            cursor_prev,
            camera_rect: camera.0,
            camera_a: camera.1,
            camera_b: camera.2,
            camera_c: camera.3,
            camera_d: camera.4,
            camera_e: camera.5,
        }
    }
}
