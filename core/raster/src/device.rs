//! Device art drawn around the screen opening, as the Mac app draws it: phone and tablet bodies
//! with a metal band, laptops with lid and base, the iMac with chin and stand. Also the solid
//! silhouette the compositor blurs into the device's shadow.

use screenshark_core::devices::{
    DeviceKind, DeviceModel, Finish, LAPTOP_BASE, LAPTOP_OVERHANG,
};
use tiny_skia::{
    BlendMode, Color, FillRule, Mask, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use crate::Image;

/// Pixels on the long side of the art the compositor gets (the silhouette is a quarter).
pub const ART_LONG_SIDE: f64 = 2048.0;

fn paint(c: [f32; 4]) -> Paint<'static> {
    let mut p = Paint::default();
    let k = |v: f32| v.clamp(0.0, 1.0);
    p.set_color(Color::from_rgba(k(c[0]), k(c[1]), k(c[2]), k(c[3])).expect("colour"));
    p.anti_alias = true;
    p
}

fn rounded(x: f64, y: f64, w: f64, h: f64, radius: f64) -> Path {
    let (x, y, w, h) = (x as f32, y as f32, w as f32, h as f32);
    let r = (radius as f32).min(w / 2.0).min(h / 2.0).max(0.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish().expect("rounded rect")
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Path {
    PathBuilder::from_rect(Rect::from_xywh(x as f32, y as f32, w as f32, h as f32).expect("rect"))
}

/// The device art at `scale` pixels per device unit, premultiplied BGRA. With `silhouette`,
/// the screen opening stays filled: the device's solid shape, for its shadow.
pub fn render(
    device: &DeviceModel,
    finish: Option<&Finish>,
    scale: f64,
    silhouette: bool,
) -> Option<Image> {
    let w = (device.width * scale).round() as u32;
    let h = (device.height * scale).round() as u32;
    let mut pm = Pixmap::new(w, h)?;
    let t = Transform::from_scale(scale as f32, scale as f32);
    let body = finish.map_or([0.3, 0.3, 0.32, 1.0], |f| {
        [
            f.color.r as f32,
            f.color.g as f32,
            f.color.b as f32,
            f.color.a as f32,
        ]
    });
    let shade = |k: f32| [body[0] * k, body[1] * k, body[2] * k, body[3]];
    let bezel = [0.02, 0.02, 0.025, 1.0];
    let fill = |pm: &mut Pixmap, path: &Path, c: [f32; 4]| {
        pm.fill_path(path, &paint(c), FillRule::Winding, t, None);
    };
    let (dw, dh) = (device.width, device.height);
    let (sx, sy, sw, sh) = (
        device.screen_x,
        device.screen_y,
        device.screen_width,
        device.screen_height,
    );

    match device.kind {
        DeviceKind::Phone | DeviceKind::Tablet => {
            let r = device.body_radius().min(dw.min(dh) / 2.0);
            fill(&mut pm, &rounded(0.0, 0.0, dw, dh, r), body);
            let band = if device.kind == DeviceKind::Phone {
                3.0
            } else {
                4.0
            };
            // Metal band with a subtle highlight along the edge.
            let edge = rounded(0.75, 0.75, dw - 1.5, dh - 1.5, r - 0.75);
            let s = Stroke {
                width: 1.5,
                ..Stroke::default()
            };
            pm.stroke_path(&edge, &paint(shade(1.18)), &s, t, None);
            let inner_r = (r - band).max(0.0);
            fill(
                &mut pm,
                &rounded(band, band, dw - 2.0 * band, dh - 2.0 * band, inner_r),
                bezel,
            );
            if device.kind == DeviceKind::Phone {
                for (x, y, bh) in [
                    (-2.0, dh * 0.2, 30.0),
                    (-2.0, dh * 0.27, 55.0),
                    (-2.0, dh * 0.34, 55.0),
                    (dw - 1.0, dh * 0.28, 85.0),
                ] {
                    fill(&mut pm, &rect(x, y, 3.0, bh), shade(0.9));
                }
            }
        }
        DeviceKind::Laptop => {
            let overhang = sw * LAPTOP_OVERHANG;
            let base_height = sw * LAPTOP_BASE;
            let lid = (overhang, 0.0, dw - 2.0 * overhang, dh - base_height);
            let lid_r = device.body_radius();
            fill(
                &mut pm,
                &rounded(lid.0, lid.1, lid.2, lid.3, lid_r),
                shade(0.82),
            );
            let rim = (sw * 0.003).max(2.0);
            fill(
                &mut pm,
                &rounded(
                    lid.0 + rim,
                    lid.1 + rim,
                    lid.2 - 2.0 * rim,
                    lid.3 - 2.0 * rim,
                    lid_r - rim,
                ),
                bezel,
            );
            // Base: full width, tapering toward the bottom, with a thumb notch at the front edge.
            let (top, bottom) = (lid.1 + lid.3, dh);
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, top as f32);
            pb.line_to(dw as f32, top as f32);
            pb.quad_to(
                dw as f32,
                bottom as f32,
                (dw - overhang) as f32,
                bottom as f32,
            );
            pb.line_to(overhang as f32, bottom as f32);
            pb.quad_to(0.0, bottom as f32, 0.0, top as f32);
            pb.close();
            let base = pb.finish()?;
            fill(&mut pm, &base, body);
            let mut clip = Mask::new(w, h)?;
            clip.fill_path(&base, FillRule::Winding, true, t);
            pm.fill_path(
                &rect(0.0, bottom - base_height * 0.3, dw, base_height * 0.3),
                &paint(shade(0.78)),
                FillRule::Winding,
                t,
                Some(&clip),
            );
            let notch_w = dw * 0.12;
            fill(
                &mut pm,
                &rounded(
                    dw / 2.0 - notch_w / 2.0,
                    top - 8.0,
                    notch_w,
                    base_height * 0.35 + 8.0,
                    base_height * 0.2,
                ),
                shade(0.86),
            );
        }
        DeviceKind::Desktop => {
            // Thin bezel, coloured chin and a stand.
            let chin = dh * 0.16;
            let panel_h = sy + sh + sy + chin;
            fill(
                &mut pm,
                &rect(dw * 0.36, panel_h - 4.0, dw * 0.28, dh - panel_h + 4.0),
                shade(0.85),
            );
            fill(&mut pm, &rounded(0.0, 0.0, dw, panel_h, 18.0), body);
            fill(
                &mut pm,
                &rounded(0.0, 0.0, dw, sy + sh + sy, 18.0),
                [0.96, 0.96, 0.96, 1.0],
            );
        }
    }

    if !silhouette {
        // Cut the screen opening.
        let mut clear = paint([0.0, 0.0, 0.0, 1.0]);
        clear.blend_mode = BlendMode::Clear;
        pm.fill_path(
            &rounded(sx, sy, sw, sh, device.screen_radius),
            &clear,
            FillRule::Winding,
            t,
            None,
        );
        if device.island {
            let (iw, ih) = (sw * 0.32, 30.0);
            fill(
                &mut pm,
                &rounded(dw / 2.0 - iw / 2.0, sy + 11.0, iw, ih, ih / 2.0),
                bezel,
            );
        }
    }
    let mut bytes = pm.take();
    for px in bytes.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Image {
        width: w,
        height: h,
        bytes,
    })
}

/// The art and shadow silhouette the compositor takes: 2048 pixels on the long side, the
/// silhouette at a quarter of that (it only feeds a blurred shadow).
pub fn art_and_silhouette(device: &DeviceModel, finish: Option<&Finish>) -> Option<(Image, Image)> {
    let scale = ART_LONG_SIDE / device.width.max(device.height);
    Some((
        render(device, finish, scale, false)?,
        render(device, finish, scale / 4.0, true)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshark_core::devices::all;

    fn alpha(image: &Image, x: u32, y: u32) -> u8 {
        image.bytes[((y * image.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn every_device_draws_with_an_open_screen() {
        for d in all() {
            let (art, silhouette) = art_and_silhouette(&d, d.finishes.first()).unwrap();
            assert_eq!(art.width.max(art.height), 2048, "{}", d.name);
            let k = f64::from(art.width) / d.width;
            let (cx, cy) = (
                ((d.screen_x + d.screen_width / 2.0) * k) as u32,
                ((d.screen_y + d.screen_height / 2.0) * k) as u32,
            );
            assert_eq!(alpha(&art, cx, cy), 0, "{}: screen not open", d.name);
            // Body opaque just outside the screen's left edge.
            let bx = ((d.screen_x * 0.5) * k) as u32;
            assert!(alpha(&art, bx.max(1), cy) > 200, "{}: no body", d.name);
            // The silhouette is solid where the screen is.
            let s = f64::from(silhouette.width) / d.width;
            let (scx, scy) = (
                (f64::from(cx) / k * s) as u32,
                (f64::from(cy) / k * s) as u32,
            );
            assert_eq!(alpha(&silhouette, scx, scy), 255, "{}", d.name);
            // Premultiplied.
            assert!(
                art.bytes
                    .chunks(4)
                    .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3])
            );
        }
    }
}
