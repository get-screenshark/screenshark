//! Hover highlights in the screen video: moments something lights up under the moving mouse
//! (a menu item, a button), for the cursor to keep in sync with (Screen Studio's
//! `cursorHoverChanges`). The recording has no cursor in it, so a change in a small box around
//! the pointer, while the rest of the screen holds still, is what the pointer is over reacting.

use screenshark_core::geometry::Point;
use screenshark_core::pointer::MouseSample;

use crate::{MediaError, VideoDecoder};

/// How often frames are compared (Hz).
const RATE: f64 = 15.0;
/// Half the box around the pointer that's watched (capture points).
const BOX: f64 = 24.0;
/// How much the box must change (mean of 0…255 brightness) to count, and by how much more
/// than the whole screen.
const LOCAL: f64 = 6.0;
const MORE_THAN_SCREEN: f64 = 4.0;
/// The pointer must have moved this far (points) in the last moment: it's arriving somewhere.
const MOVING: f64 = 4.0;
/// Highlights closer together than this (s) are one.
const APART: f64 = 0.4;

/// The hover highlights in `video` (a decoder of the screen recording), with the pointer at
/// `mouse` (capture points) and `scale` video pixels per point; `progress` gets 0…1.
pub fn hover_changes(
    video: &mut dyn VideoDecoder,
    mouse: &[MouseSample],
    scale: (f64, f64),
    duration: f64,
    progress: &mut dyn FnMut(f64),
) -> Result<Vec<(f64, Point)>, MediaError> {
    let at = |t: f64| -> Option<Point> {
        let i = mouse.partition_point(|m| m.t <= t);
        mouse.get(i.checked_sub(1)?).map(|m| Point::new(m.x, m.y))
    };
    let mut out: Vec<(f64, Point)> = Vec::new();
    let mut previous: Option<(Vec<u8>, u32, u32)> = None;
    let steps = (duration * RATE).ceil() as usize;
    for k in 0..steps {
        let t = k as f64 / RATE;
        let Some(frame) = video.frame_at(t)? else {
            break;
        };
        let (w, h) = (frame.image.width, frame.image.height);
        let bytes = &frame.image.bytes;
        if let (Some((before, pw, ph)), Some(p), Some(earlier)) = (&previous, at(t), at(t - 0.3))
            && (*pw, *ph) == (w, h)
            && p.distance(earlier) > MOVING
            && out.last().is_none_or(|(last, _)| t - last > APART)
        {
            let luma = |b: &[u8], x: u32, y: u32| {
                let o = ((y * w + x) * 4) as usize;
                0.11 * f64::from(b[o]) + 0.59 * f64::from(b[o + 1]) + 0.3 * f64::from(b[o + 2])
            };
            let diff = |x0: u32, y0: u32, x1: u32, y1: u32, step: u32| {
                let (mut sum, mut n) = (0.0, 0u32);
                for y in (y0..y1).step_by(step as usize) {
                    for x in (x0..x1).step_by(step as usize) {
                        sum += (luma(bytes, x, y) - luma(before, x, y)).abs();
                        n += 1;
                    }
                }
                if n == 0 { 0.0 } else { sum / f64::from(n) }
            };
            let (cx, cy) = (p.x * scale.0, p.y * scale.1);
            let (bx, by) = (BOX * scale.0, BOX * scale.1);
            let clampx = |v: f64| v.clamp(0.0, f64::from(w)) as u32;
            let clampy = |v: f64| v.clamp(0.0, f64::from(h)) as u32;
            let local = diff(
                clampx(cx - bx),
                clampy(cy - by),
                clampx(cx + bx),
                clampy(cy + by),
                2,
            );
            let screen = diff(0, 0, w, h, 16);
            if local > LOCAL && local > MORE_THAN_SCREEN * screen {
                out.push((t, p));
            }
        }
        previous = Some((bytes.clone(), w, h));
        progress((k + 1) as f64 / steps.max(1) as f64);
    }
    Ok(out)
}
