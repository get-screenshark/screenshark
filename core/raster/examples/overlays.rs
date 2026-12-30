//! Draws sample captions, a keystroke badge and a text item over a wallpaper: `overlays <out.png>`.

use screenshark_core::geometry::Point;
use screenshark_core::model::{CaptionGrowth, CaptionTheme, Color};
use screenshark_core::package::style::{Background, CaptionFont};
use screenshark_core::scene::{
    MOD_COMMAND, MOD_SHIFT, Overlay, OverlayKey, OverlayKind, OverlayWord, ShortcutEvent,
};
use screenshark_raster::background::{Sources, render};
use screenshark_raster::text::TextRenderer;

fn overlay(kind: OverlayKind, text: &str, y: f64, size: f64, color: Color) -> Overlay {
    Overlay {
        kind,
        text: text.into(),
        center: Point::new(640.0, y),
        font_size: size,
        color,
        shows_background: true,
        opacity: 1.0,
        words: if kind == OverlayKind::Caption {
            text.split(' ')
                .enumerate()
                .map(|(i, w)| OverlayWord {
                    text: w.into(),
                    opacity: if i < 4 {
                        1.0
                    } else if i == 4 {
                        0.5
                    } else {
                        0.0
                    },
                    offset_y: 0.0,
                    offset_x: if i == 4 { 10.0 } else { 0.0 },
                    shown: i <= 4,
                })
                .collect()
        } else {
            Vec::new()
        },
        growth: CaptionGrowth::EntireLine,
        unit: 1.0,
        // A band around `y`, so captions sit there too.
        area: screenshark_core::geometry::Rect::new(0.0, y - size, 1280.0, size * 2.0),
        anchor: Point::new(0.5, 0.5),
        keys: Vec::new(),
    }
}

/// A keystroke overlay showing `label` with `modifiers`, as the scene lays its keycaps out.
fn keys(label: &str, modifiers: u32, y: f64, size: f64) -> Overlay {
    let event = ShortcutEvent { start: 0.0, last: 0.0, label: label.into(), modifiers };
    Overlay {
        keys: event
            .keys()
            .into_iter()
            .map(|c| OverlayKey {
                label: c.label,
                symbol: c.symbol,
                placement: c.placement,
                width: c.width,
                opacity: 1.0,
                offset_y: 0.0,
                offset_x: 0.0,
            })
            .collect(),
        ..overlay(OverlayKind::Keystroke, label, y, size, Color::WHITE)
    }
}

fn main() {
    let out = std::env::args().nth(1).expect("usage: overlays <out.png>");
    let (w, h) = (1280u32, 720u32);
    let bg = render(
        &Background::Wallpaper("Aurora".into()),
        w,
        h,
        0.0,
        &Sources::default(),
    );
    let mut text = TextRenderer::new();
    let dark = text
        .render(
            &[
                overlay(
                    OverlayKind::Text,
                    "ScreenShark on Linux",
                    110.0,
                    56.0,
                    Color::WHITE,
                ),
                keys("K", MOD_COMMAND | MOD_SHIFT, 260.0, 90.0),
                keys("Space", 0, 370.0, 70.0),
                overlay(
                    OverlayKind::Caption,
                    "Captions fade in word by word as you speak",
                    480.0,
                    36.0,
                    Color::WHITE,
                ),
            ],
            CaptionFont::Sans,
            CaptionTheme::Dark,
            w,
            h,
        )
        .unwrap();
    let light = text
        .render(
            &[overlay(
                OverlayKind::Caption,
                "A light serif caption with growing box",
                620.0,
                36.0,
                Color::new(0.08, 0.08, 0.1, 1.0),
            )],
            CaptionFont::Serif,
            CaptionTheme::Light,
            w,
            h,
        )
        .unwrap();
    let mut img = image::RgbaImage::new(w, h);
    for i in 0..(w * h) as usize {
        let o = i * 4;
        let mut px = [
            bg.bytes[o + 2] as f32,
            bg.bytes[o + 1] as f32,
            bg.bytes[o] as f32,
        ];
        for layer in [&dark, &light] {
            let a = f32::from(layer.bytes[o + 3]) / 255.0;
            let src = [layer.bytes[o + 2], layer.bytes[o + 1], layer.bytes[o]];
            for c in 0..3 {
                px[c] = f32::from(src[c]) + px[c] * (1.0 - a);
            }
        }
        img.put_pixel(
            (i as u32) % w,
            (i as u32) / w,
            image::Rgba([px[0] as u8, px[1] as u8, px[2] as u8, 255]),
        );
    }
    img.save(&out).expect("write");
}
