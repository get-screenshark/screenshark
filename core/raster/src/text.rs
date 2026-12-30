//! Text overlays — captions, keystroke badges and text items — drawn as the Mac app draws them,
//! with the bundled fonts (see `fonts/README.md`) so they look the same on every platform.
//! System fonts fill in for characters the bundled ones lack (emoji, other scripts).

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap,
    fontdb,
};
use screenshark_core::geometry::Point;
use screenshark_core::model::{CaptionGrowth, CaptionTheme, Color};
use screenshark_core::package::style::CaptionFont;
use screenshark_core::scene::{KeyPlacement, Overlay, OverlayKind};
use tiny_skia::{
    FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, SpreadMode, Stroke, Transform,
};

use crate::Image;
use crate::canvas::Canvas;
use crate::cursor::layer as pixmap_layer;

const FONTS: [&[u8]; 5] = [
    include_bytes!("../fonts/Inter-Medium.ttf"),
    include_bytes!("../fonts/Inter-SemiBold.ttf"),
    include_bytes!("../fonts/Inter-Bold.ttf"),
    include_bytes!("../fonts/SourceSerif4-Semibold.ttf"),
    include_bytes!("../fonts/JetBrainsMono-SemiBold.ttf"),
];

/// A typeface and weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Face {
    family: &'static str,
    weight: Weight,
}

fn caption_face(font: CaptionFont) -> Face {
    match font {
        // The lightest bundled Inter (captions use the regular weight).
        CaptionFont::Sans => Face {
            family: "Inter",
            weight: Weight::MEDIUM,
        },
        CaptionFont::Serif => Face {
            family: "Source Serif 4",
            weight: Weight::SEMIBOLD,
        },
        CaptionFont::Mono => Face {
            family: "JetBrains Mono",
            weight: Weight::SEMIBOLD,
        },
    }
}

/// Vertical metrics of a face at a size, in pixels.
#[derive(Debug, Clone, Copy)]
struct VMetrics {
    ascent: f32,
    /// Positive, below the baseline.
    descent: f32,
    leading: f32,
}

/// Lays out and draws text overlays.
pub struct TextRenderer {
    fonts: FontSystem,
    glyphs: SwashCache,
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRenderer {
    /// A renderer with the bundled fonts, plus the system's fonts as fallback. The system is
    /// scanned once per process (it takes tens of milliseconds, and the editor makes a renderer
    /// for every edit); each renderer starts from a copy of that list.
    pub fn new() -> Self {
        static FONTS_FOUND: std::sync::OnceLock<fontdb::Database> = std::sync::OnceLock::new();
        let db = FONTS_FOUND.get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            for data in FONTS {
                db.load_font_data(data.to_vec());
            }
            db
        });
        Self::with_database(db.clone())
    }

    /// A renderer with only the bundled fonts (deterministic everywhere; for tests).
    pub fn bundled_only() -> Self {
        let mut db = fontdb::Database::new();
        for data in FONTS {
            db.load_font_data(data.to_vec());
        }
        Self::with_database(db)
    }

    fn with_database(db: fontdb::Database) -> Self {
        Self {
            fonts: FontSystem::new_with_locale_and_db("en-US".into(), db),
            glyphs: SwashCache::new(),
        }
    }

    fn attrs(face: Face) -> Attrs<'static> {
        Attrs::new()
            .family(Family::Name(face.family))
            .weight(face.weight)
    }

    fn metrics(&mut self, face: Face, size: f32) -> VMetrics {
        let id = self.fonts.db().query(&fontdb::Query {
            families: &[fontdb::Family::Name(face.family)],
            weight: fontdb::Weight(face.weight.0),
            ..Default::default()
        });
        let m = id
            .and_then(|id| self.fonts.get_font(id, fontdb::Weight(face.weight.0)))
            .map(|f| f.as_swash().metrics(&[]));
        match m {
            Some(m) => {
                let k = size / f32::from(m.units_per_em.max(1));
                VMetrics {
                    ascent: m.ascent * k,
                    descent: m.descent * k,
                    leading: m.leading * k,
                }
            }
            None => VMetrics {
                ascent: size * 0.97,
                descent: size * 0.24,
                leading: 0.0,
            },
        }
    }

    /// A shaped buffer of `text`, wrapped at `width` if given.
    fn shape(&mut self, text: &str, face: Face, size: f32, width: Option<f32>) -> Buffer {
        let m = self.metrics(face, size);
        let line_height = (m.ascent + m.descent + m.leading).max(1.0);
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_height));
        buffer.set_wrap(if width.is_some() {
            Wrap::Word
        } else {
            Wrap::None
        });
        buffer.set_size(width, None);
        buffer.set_text(text, &Self::attrs(face), Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        buffer
    }

    /// The width of `text` on one line.
    fn width(&mut self, text: &str, face: Face, size: f32) -> f32 {
        let buffer = self.shape(text, face, size, None);
        buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    /// The width of caption text in `font` at `size` (to break transcript captions into lines).
    pub fn measure_caption(&mut self, text: &str, font: CaptionFont, size: f64) -> f64 {
        f64::from(self.width(text, caption_face(font), size as f32))
    }

    /// Draws `buffer`'s lines with the first baseline at `(x, baseline)`, each line shifted
    /// right by `indent(line width)`, in `color` scaled by `alpha`.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        canvas: &mut Canvas,
        buffer: &Buffer,
        x: f32,
        baseline: f32,
        indent: impl Fn(f32) -> f32,
        color: Color,
        alpha: f32,
    ) {
        let first = buffer.layout_runs().next().map_or(0.0, |r| r.line_y);
        let rgb = [color.r as f32, color.g as f32, color.b as f32];
        let alpha = color.a as f32 * alpha;
        for run in buffer.layout_runs() {
            let ox = x + indent(run.line_w);
            let oy = baseline + run.line_y - first;
            for glyph in run.glyphs {
                let physical = glyph.physical((ox, oy), 1.0);
                let Some(image) = self.glyphs.get_image(&mut self.fonts, physical.cache_key) else {
                    continue;
                };
                let p = image.placement;
                let (gx, gy) = (physical.x + p.left, physical.y - p.top);
                for row in 0..p.height as i32 {
                    let y = gy + row;
                    if y < 0 || y >= canvas.height as i32 {
                        continue;
                    }
                    for col in 0..p.width as i32 {
                        let xx = gx + col;
                        if xx < 0 || xx >= canvas.width as i32 {
                            continue;
                        }
                        let i = (row * p.width as i32 + col) as usize;
                        let src = match image.content {
                            SwashContent::Mask => {
                                let a = f32::from(image.data[i]) / 255.0 * alpha;
                                [rgb[0] * a, rgb[1] * a, rgb[2] * a, a]
                            }
                            SwashContent::Color => {
                                let c = &image.data[i * 4..i * 4 + 4];
                                let a = f32::from(c[3]) / 255.0 * alpha;
                                let v = |b: u8| f32::from(b) / 255.0 * a;
                                [v(c[0]), v(c[1]), v(c[2]), a]
                            }
                            SwashContent::SubpixelMask => {
                                let a = f32::from(image.data[i * 4 + 1]) / 255.0 * alpha;
                                [rgb[0] * a, rgb[1] * a, rgb[2] * a, a]
                            }
                        };
                        let dst = &mut canvas.px[y as usize * canvas.width + xx as usize];
                        for c in 0..4 {
                            dst[c] = src[c] + dst[c] * (1.0 - src[3]);
                        }
                    }
                }
            }
        }
    }

    /// The overlays of one frame at `width × height`, premultiplied BGRA; `None` if there is
    /// nothing to draw. Captions use `caption_font` and `caption_theme`.
    pub fn render(
        &mut self,
        overlays: &[Overlay],
        caption_font: CaptionFont,
        caption_theme: CaptionTheme,
        width: u32,
        height: u32,
    ) -> Option<Image> {
        if overlays.is_empty() {
            return None;
        }
        let mut canvas = Canvas::new(width as usize, height as usize, [0.0; 4]);
        for o in overlays {
            let mut layer = Canvas::new(width as usize, height as usize, [0.0; 4]);
            if o.kind == OverlayKind::Caption && !o.words.is_empty() {
                self.caption(&mut layer, o, caption_font, caption_theme);
            } else if o.kind == OverlayKind::Keystroke && !o.keys.is_empty() {
                self.keycaps(&mut layer, o);
            } else {
                self.label(&mut layer, o);
            }
            // The whole overlay fades as one (a transparency layer).
            let k = o.opacity.clamp(0.0, 1.0) as f32;
            for p in &mut layer.px {
                *p = p.map(|v| v * k);
            }
            canvas.draw_over(&layer);
        }
        Some(canvas.to_premultiplied_image())
    }

    /// A caption line in its box, placed at the overlay's anchor in its area. Words appear,
    /// fade or slide in one by one; the box covers the line or grows over the words spoken.
    fn caption(&mut self, layer: &mut Canvas, o: &Overlay, font: CaptionFont, theme: CaptionTheme) {
        if o.words.iter().all(|w| w.opacity <= 0.001) {
            return;
        }
        let face = caption_face(font);
        let size = o.font_size as f32;
        let widths: Vec<f32> = o
            .words
            .iter()
            .map(|w| self.width(&w.text, face, size))
            .collect();
        let space = self.width(" ", face, size);
        let total = widths.iter().sum::<f32>() + space * o.words.len().saturating_sub(1) as f32;
        let m = self.metrics(face, size);
        let (pad_x, pad_y) = (size * 0.5, size * 0.25);
        let line_height = m.ascent + m.descent;
        let box_h = line_height + pad_y * 2.0;
        let (area, anchor) = (o.area, o.anchor);
        let place_x = |w: f32| area.x as f32 + (area.w as f32 - w) * anchor.x as f32;
        let box_y = area.y as f32 + (area.h as f32 - box_h) * anchor.y as f32;

        // The box covers the whole line, or the words shown so far: from the line's left edge
        // (expanding) or re-centred (centered).
        let full_x = place_x(total + pad_x * 2.0);
        let shown = o.words.iter().filter(|w| w.shown).count();
        let shown_w = if shown > 0 {
            widths[..shown].iter().sum::<f32>() + space * (shown - 1) as f32
        } else {
            0.0
        };
        let (box_x, box_w) = match o.growth {
            CaptionGrowth::EntireLine => (full_x, total + pad_x * 2.0),
            CaptionGrowth::Left => (full_x, shown_w + pad_x * 2.0),
            CaptionGrowth::Center => {
                let w = shown_w + pad_x * 2.0;
                (place_x(w), w)
            }
        };
        if shown > 0 || o.growth == CaptionGrowth::EntireLine {
            let unit = o.unit as f32;
            let path = rounded_rect((box_x, box_y, box_w, box_h), 12.0 * unit);
            let dark = theme == CaptionTheme::Dark;
            let (w, h) = (layer.width as u32, layer.height as u32);
            let shapes = pixmap_layer(w, h, |p| {
                // A faint 10-unit outline in the opposite colour, then the opaque box.
                let s = Stroke {
                    width: 10.0 * unit,
                    ..Stroke::default()
                };
                let outline = if dark { 1.0 } else { 0.0 };
                p.stroke_path(&path, &fill(outline, 0.1), &s, Transform::identity(), None);
                let back = if dark { 0.0 } else { 1.0 };
                p.fill_path(
                    &path,
                    &fill(back, 1.0),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            });
            layer.draw_over(&shapes);
        }

        let line_x = box_x + pad_x;
        let baseline = box_y + pad_y + m.ascent;
        let mut x = line_x;
        for (i, word) in o.words.iter().enumerate() {
            let wx = x;
            x += widths[i] + space;
            if word.opacity <= 0.001 {
                continue;
            }
            let buffer = self.shape(&word.text, face, size, None);
            self.draw(
                layer,
                &buffer,
                wx + word.offset_x as f32,
                baseline + word.offset_y as f32,
                |_| 0.0,
                o.color,
                word.opacity as f32,
            );
        }
    }

    /// A shortcut as separate keycaps in a row, placed at the overlay's anchor in its area:
    /// a dark gradient body in a lighter gradient rim, with a soft shadow. As Screen Studio's:
    /// a modifier (or esc, tab, delete) has its symbol top left at a third of the key's height
    /// and its word bottom left at 0.225, weight 500; space both centred; any other key its
    /// label in the middle at a third. Labels too wide shrink to fit inside the key's margin.
    fn keycaps(&mut self, layer: &mut Canvas, o: &Overlay) {
        let face = Face {
            family: "Inter",
            weight: Weight::MEDIUM,
        };
        let height = o.font_size as f32;
        let big = height * 0.33;
        let word = height * 0.225;
        let inset = height * 0.125;
        let widths: Vec<f32> = o.keys.iter().map(|k| k.width as f32 * height).collect();
        let gap = height * 0.1;
        let row_w = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
        let (area, anchor) = (o.area, o.anchor);
        let row_x = area.x as f32 + (area.w as f32 - row_w) * anchor.x as f32;
        let row_y = area.y as f32 + (area.h as f32 - height) * anchor.y as f32;
        let border = height * 3.0 / 256.0;
        let radius = height * 128.0 / 1080.0;
        let blur = height * 200.0 / 1080.0;
        let shadow_y = height * 25.0 / 1080.0;
        let pad = (blur * 1.5 + shadow_y).ceil() + 2.0;
        let mut x = row_x;
        for (k, &kw) in o.keys.iter().zip(&widths) {
            let key_x = x;
            x += kw + gap;
            if k.opacity <= 0.001 {
                continue;
            }
            let (w, h) = ((kw + pad * 2.0).ceil() as u32, (height + pad * 2.0).ceil() as u32);
            // Shadow: the key's shape, blurred, below it.
            let mut key = pixmap_layer(w, h, |p| {
                let path = rounded_rect((pad, pad + shadow_y, kw, height), radius);
                p.fill_path(&path, &fill(0.0, 0.33), FillRule::Winding, Transform::identity(), None);
            });
            key.blur(f64::from(blur) / 2.0);
            let cap = pixmap_layer(w, h, |p| {
                let rim = rounded_rect((pad, pad, kw, height), radius);
                p.fill_path(
                    &rim,
                    &vertical(pad, pad + height, 0x65, 0x19),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                let body = rounded_rect(
                    (pad + border, pad + border, kw - border * 2.0, height - border * 2.0),
                    (radius - border).max(0.0),
                );
                p.fill_path(
                    &body,
                    &vertical(pad, pad + height, 0x2b, 0x19),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            });
            key.draw_over(&cap);
            let room = (kw - inset * 2.0).max(1.0);
            // Text of `size` (shrunk to fit), its left edge at `x` (or centred on it), at the
            // key's top margin (`v` < 0), middle (0) or bottom margin (> 0).
            let mut text = |label: &str, f: Face, size: f32, x: f32, centred: bool, v: i8| {
                let size = size * (room / self.width(label, f, size).max(1e-3)).min(1.0);
                let m = self.metrics(f, size);
                let tall = m.ascent - m.descent;
                let top = match v {
                    v if v < 0 => pad + inset,
                    0 => pad + (height - tall) / 2.0,
                    _ => pad + height - inset - tall,
                };
                let buffer = self.shape(label, f, size, None);
                let w = buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
                let left = if centred { x - w / 2.0 } else { x };
                self.draw(&mut key, &buffer, left, top + m.ascent, |_| 0.0, o.color, 1.0);
            };
            let regular = Face { weight: Weight::NORMAL, family: face.family };
            match k.placement {
                KeyPlacement::Center => text(&k.label, regular, big, pad + kw / 2.0, true, 0),
                placement => {
                    let centred = placement == KeyPlacement::BottomCenter;
                    let x = if centred { pad + kw / 2.0 } else { pad + inset };
                    if let Some(symbol) = &k.symbol {
                        text(symbol, regular, big, x, centred, -1);
                    }
                    text(&k.label, face, word, x, centred, 1);
                }
            }
            draw_at(
                layer,
                &key,
                (key_x - pad + k.offset_x as f32).round() as i64,
                (row_y - pad + k.offset_y as f32).round() as i64,
                k.opacity as f32,
            );
        }
    }

    /// A keystroke badge, a text item, or a caption without word timing: centred, wrapped
    /// lines on an optional dark box.
    fn label(&mut self, layer: &mut Canvas, o: &Overlay) {
        let weight = match o.kind {
            OverlayKind::Keystroke => Weight::SEMIBOLD,
            OverlayKind::Text => Weight::BOLD,
            OverlayKind::Caption => Weight::MEDIUM,
        };
        let face = Face {
            family: "Inter",
            weight,
        };
        let size = o.font_size as f32;
        let max_width = layer.width as f32
            * if o.kind == OverlayKind::Caption {
                0.8
            } else {
                0.9
            };
        let buffer = self.shape(&o.text, face, size, Some(max_width));
        let m = self.metrics(face, size);
        let line_height = m.ascent + m.descent + m.leading;
        let lines = buffer.layout_runs().count().max(1) as f32;
        let fit_w = buffer.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        let fit_h = lines * line_height;
        let center = point(o.center);
        let rect = (
            center.0 - fit_w / 2.0,
            center.1 - fit_h / 2.0,
            fit_w.ceil(),
            fit_h.ceil(),
        );
        if o.shows_background {
            let (pad_x, pad_y) = (size * 0.6, size * 0.3);
            let radius = size
                * if o.kind == OverlayKind::Keystroke {
                    0.45
                } else {
                    0.4
                };
            let path = rounded_rect(
                (
                    rect.0 - pad_x,
                    rect.1 - pad_y,
                    rect.2 + pad_x * 2.0,
                    rect.3 + pad_y * 2.0,
                ),
                radius,
            );
            let (w, h) = (layer.width as u32, layer.height as u32);
            let bg = pixmap_layer(w, h, |p| {
                p.fill_path(
                    &path,
                    &fill(0.06, 0.72),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            });
            layer.draw_over(&bg);
        }
        let frame_w = rect.2;
        self.draw(
            layer,
            &buffer,
            rect.0,
            rect.1 + m.ascent,
            |line_w| (frame_w - line_w) / 2.0,
            o.color,
            1.0,
        );
    }
}

fn point(p: Point) -> (f32, f32) {
    (p.x as f32, p.y as f32)
}

/// A vertical gradient between two greys (`0xRR` levels) from `top` to `bottom`.
fn vertical(top: f32, bottom: f32, from: u8, to: u8) -> Paint<'static> {
    let mut p = Paint::default();
    let stops = vec![
        GradientStop::new(0.0, tiny_skia::Color::from_rgba8(from, from, from, 255)),
        GradientStop::new(1.0, tiny_skia::Color::from_rgba8(to, to, to, 255)),
    ];
    if let Some(shader) = LinearGradient::new(
        tiny_skia::Point::from_xy(0.0, top),
        tiny_skia::Point::from_xy(0.0, bottom),
        stops,
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        p.shader = shader;
    }
    p.anti_alias = true;
    p
}

/// Composites `src` over `dst` with its top-left corner at `(x, y)`, scaled by `alpha`.
fn draw_at(dst: &mut Canvas, src: &Canvas, x: i64, y: i64, alpha: f32) {
    for row in 0..src.height as i64 {
        let dy = y + row;
        if dy < 0 || dy >= dst.height as i64 {
            continue;
        }
        for col in 0..src.width as i64 {
            let dx = x + col;
            if dx < 0 || dx >= dst.width as i64 {
                continue;
            }
            let s = src.px[(row * src.width as i64 + col) as usize].map(|v| v * alpha);
            let d = &mut dst.px[(dy * dst.width as i64 + dx) as usize];
            for c in 0..4 {
                d[c] = s[c] + d[c] * (1.0 - s[3]);
            }
        }
    }
}

fn fill(grey: f32, alpha: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(
        tiny_skia::Color::from_rgba(grey, grey, grey, alpha.clamp(0.0, 1.0)).expect("colour"),
    );
    p.anti_alias = true;
    p
}

/// A rectangle `(x, y, w, h)` with corners of `radius` (at most half the shorter side).
fn rounded_rect((x, y, w, h): (f32, f32, f32, f32), radius: f32) -> Path {
    let r = radius.min(w / 2.0).min(h / 2.0).max(0.0);
    // Cubic Bézier approximation of a quarter circle.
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
    pb.finish().unwrap_or_else(|| {
        PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(x, y, w.max(1.0), h.max(1.0)).expect("rect"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshark_core::scene::OverlayWord;

    fn overlay(kind: OverlayKind, text: &str, words: Vec<OverlayWord>) -> Overlay {
        Overlay {
            kind,
            text: text.into(),
            center: Point::new(320.0, 300.0),
            font_size: 32.0,
            color: Color::WHITE,
            shows_background: true,
            opacity: 1.0,
            words,
            growth: CaptionGrowth::EntireLine,
            unit: 1.0,
            area: screenshark_core::geometry::Rect::new(0.0, 0.0, 640.0, 400.0),
            anchor: Point::new(0.5, 0.5),
            keys: Vec::new(),
        }
    }

    fn word(text: &str, opacity: f64, shown: bool) -> OverlayWord {
        OverlayWord {
            text: text.into(),
            opacity,
            offset_y: 0.0,
            offset_x: 0.0,
            shown,
        }
    }

    /// Rows with any visible pixel, as `(first, last)`.
    fn rows(image: &Image) -> Option<(u32, u32)> {
        let w = image.width;
        let rows: Vec<u32> = (0..image.height)
            .filter(|&y| (0..w).any(|x| image.bytes[((y * w + x) * 4 + 3) as usize] > 20))
            .collect();
        Some((*rows.first()?, *rows.last()?))
    }

    /// Columns with any visible pixel, as `(first, last)`.
    fn extent(image: &Image) -> Option<(u32, u32)> {
        let w = image.width;
        let cols: Vec<u32> = (0..w)
            .filter(|&x| {
                (0..image.height).any(|y| image.bytes[((y * w + x) * 4 + 3) as usize] > 20)
            })
            .collect();
        Some((*cols.first()?, *cols.last()?))
    }

    #[test]
    fn bundled_fonts_load_and_measure() {
        let mut t = TextRenderer::bundled_only();
        for font in [CaptionFont::Sans, CaptionFont::Serif, CaptionFont::Mono] {
            let w = t.measure_caption("Hello world", font, 40.0);
            assert!((150.0..350.0).contains(&w), "{font:?}: {w}");
        }
        // Monospace: every character the same width.
        let i = t.measure_caption("iiii", CaptionFont::Mono, 40.0);
        let m = t.measure_caption("MMMM", CaptionFont::Mono, 40.0);
        assert!((i - m).abs() < 0.5);
    }

    #[test]
    fn keystroke_badge_is_centred_with_a_box() {
        let mut t = TextRenderer::bundled_only();
        let image = t
            .render(
                &[overlay(OverlayKind::Keystroke, "⌘K", vec![])],
                CaptionFont::Sans,
                CaptionTheme::Dark,
                640,
                400,
            )
            .unwrap();
        let (a, b) = extent(&image).unwrap();
        assert!(((a + b) as f32 / 2.0 - 320.0).abs() < 3.0, "{a}…{b}");
        // Premultiplied: no channel above alpha.
        assert!(
            image
                .bytes
                .chunks(4)
                .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3])
        );
    }

    #[test]
    fn caption_box_grows_with_shown_words() {
        let mut t = TextRenderer::bundled_only();
        let words = |n: usize| {
            ["one", "two", "three", "four"]
                .iter()
                .enumerate()
                .map(|(i, w)| word(w, if i < n { 1.0 } else { 0.0 }, i < n))
                .collect::<Vec<_>>()
        };
        let mut left = overlay(OverlayKind::Caption, "one two three four", words(1));
        left.growth = CaptionGrowth::Left;
        let one = t
            .render(
                &[left.clone()],
                CaptionFont::Sans,
                CaptionTheme::Dark,
                640,
                400,
            )
            .unwrap();
        left.words = words(4);
        let all = t
            .render(&[left], CaptionFont::Sans, CaptionTheme::Dark, 640, 400)
            .unwrap();
        let (a1, b1) = extent(&one).unwrap();
        let (a4, b4) = extent(&all).unwrap();
        // Left-anchored: same start, wider box.
        assert!(
            (a1 as i32 - a4 as i32).abs() <= 1 && b4 > b1 + 80,
            "{a1}…{b1} vs {a4}…{b4}"
        );
        // Nothing visible yet: nothing drawn.
        let none = overlay(OverlayKind::Caption, "one", vec![word("one", 0.0, false)]);
        let empty = t
            .render(&[none], CaptionFont::Sans, CaptionTheme::Dark, 640, 400)
            .unwrap();
        assert!(empty.bytes.iter().all(|&b| b == 0));
    }

    #[test]
    fn captions_sit_at_their_anchor() {
        let mut t = TextRenderer::bundled_only();
        let mut o = overlay(OverlayKind::Caption, "hello there", vec![
            word("hello", 1.0, true),
            word("there", 1.0, true),
        ]);
        o.area = screenshark_core::geometry::Rect::new(40.0, 40.0, 560.0, 320.0);
        o.anchor = Point::new(0.5, 1.0);
        let image = t
            .render(&[o], CaptionFont::Sans, CaptionTheme::Light, 640, 400)
            .unwrap();
        let (top, bottom) = rows(&image).unwrap();
        // The box's bottom on the area's bottom (plus the outline's half width).
        assert!((355..=366).contains(&bottom), "{top}…{bottom}");
        let (a, b) = extent(&image).unwrap();
        assert!(((a + b) as f32 / 2.0 - 320.0).abs() < 3.0, "{a}…{b}");
    }

    #[test]
    fn shortcut_keys_are_separate_caps() {
        use screenshark_core::scene::OverlayKey;
        let mut t = TextRenderer::bundled_only();
        let mut o = overlay(OverlayKind::Keystroke, "K", vec![]);
        o.font_size = 60.0;
        o.anchor = Point::new(0.5, 1.0);
        o.keys = ["⌘", "K"]
            .iter()
            .map(|l| OverlayKey {
                label: (*l).into(),
                symbol: None,
                placement: KeyPlacement::Center,
                width: 1.0,
                opacity: 1.0,
                offset_y: 0.0,
                offset_x: 0.0,
            })
            .collect();
        let image = t
            .render(&[o], CaptionFont::Sans, CaptionTheme::Dark, 640, 400)
            .unwrap();
        // Two caps of 60 with a gap of 6, centred.
        let opaque = |x: u32| image.bytes[((370 * 640 + x) * 4 + 3) as usize] > 200;
        assert!(opaque(320 - 33) && opaque(320 + 33));
        assert!(!opaque(320));
        assert!(!opaque(320 - 70) && !opaque(320 + 70));
    }
}
