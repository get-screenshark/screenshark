//! The built-in vector cursors, drawn as the Mac app draws them: arrows in an 18 × 24 pt box
//! at 8× (hotspot at 2, 2 pt), and a dot.

use screenshark_core::scene::{
    CURSOR_ARROW, CURSOR_ARROW_LIGHT, CURSOR_DOT, CURSOR_MINIMAL, CursorKind, set_cursor_ids,
    set_cursor_of,
};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

use crate::Image;
use crate::canvas::Canvas;

/// Pixels per point the arrows are drawn at.
const SCALE: f32 = 8.0;

/// The image of a built-in cursor id, or `None` for other ids.
pub fn built_in(id: i32) -> Option<Image> {
    match id {
        CURSOR_ARROW => Some(arrow(0.05, 1.0)),
        CURSOR_ARROW_LIGHT => Some(arrow(1.0, 0.08)),
        CURSOR_MINIMAL => Some(minimal()),
        CURSOR_DOT => Some(dot()),
        id => set_cursor_of(id).map(|(light, kind)| set_cursor(kind, light)),
    }
}

/// `(id, visible height fraction)` of every built-in cursor, for the scene's sizing.
pub fn built_in_visible_heights() -> Vec<(i32, f64)> {
    [CURSOR_ARROW, CURSOR_ARROW_LIGHT, CURSOR_MINIMAL, CURSOR_DOT]
        .into_iter()
        .chain(set_cursor_ids())
        .filter_map(|id| built_in(id).map(|i| (id, visible_height_fraction(&i))))
        .collect()
}

/// Height of the rows holding solid pixels as a fraction of the image height: a pixel counts when
/// its alpha is at least the mean alpha of the pixels that are not fully clear, which leaves out
/// soft shadows and antialiased fringes.
pub fn visible_height_fraction(image: &Image) -> f64 {
    let (w, h) = (image.width as usize, image.height as usize);
    if w == 0 || h == 0 {
        return 1.0;
    }
    let (sum, count) = image
        .bytes
        .chunks(4)
        .map(|p| p[3])
        .filter(|&a| a > 0)
        .fold((0u64, 0u64), |(s, n), a| (s + u64::from(a), n + 1));
    if count == 0 {
        return 1.0;
    }
    let threshold = sum as f64 / count as f64;
    let visible = |y: usize| {
        image.bytes[y * w * 4..(y + 1) * w * 4]
            .chunks(4)
            .any(|p| f64::from(p[3]) >= threshold)
    };
    match (
        (0..h).find(|&y| visible(y)),
        (0..h).rev().find(|&y| visible(y)),
    ) {
        (Some(top), Some(bottom)) => (bottom - top + 1) as f64 / h as f64,
        _ => 1.0,
    }
}

fn gray(v: f32, a: f32) -> Color {
    Color::from_rgba(v, v, v, a).expect("valid colour")
}

fn paint(color: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color);
    p.anti_alias = true;
    p
}

/// A transparent layer of `w × h` with `draw` applied.
pub(crate) fn layer(w: u32, h: u32, draw: impl FnOnce(&mut Pixmap)) -> Canvas {
    let mut pixmap = Pixmap::new(w, h).expect("non-empty");
    draw(&mut pixmap);
    let px = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p.map(|v| f32::from(v) / 255.0))
        .collect();
    Canvas {
        width: w as usize,
        height: h as usize,
        px,
    }
}

/// A soft drop shadow of `shape`'s coverage: `blur` and `offset_y` (downward) in pixels, as
/// Core Graphics applies them (unaffected by the drawing scale).
fn shadow(shape: &Canvas, blur: f64, offset_y: f64, alpha: f32) -> Canvas {
    let mut mask = shape.clone();
    for p in &mut mask.px {
        *p = [0.0, 0.0, 0.0, p[3]];
    }
    // Core Graphics' shadow blur is roughly a Gaussian of half that standard deviation.
    mask.blur(blur / 2.0);
    let mut out = Canvas::new(shape.width, shape.height, [0.0; 4]);
    for y in 0..shape.height {
        for x in 0..shape.width {
            let a = mask.bilinear(x as f64, y as f64 - offset_y)[3] * alpha;
            out.px[y * shape.width + x] = [0.0, 0.0, 0.0, a];
        }
    }
    out
}

fn polygon(points: &[(f32, f32)]) -> Path {
    let mut pb = PathBuilder::new();
    pb.move_to(points[0].0, points[0].1);
    for &(x, y) in &points[1..] {
        pb.line_to(x, y);
    }
    pb.close();
    pb.finish().expect("valid path")
}

/// The classic arrow: filled with grey `fill`, outlined in grey `stroke`.
fn arrow(fill: f32, stroke: f32) -> Image {
    let (w, h) = ((18.0 * SCALE) as u32, (24.0 * SCALE) as u32);
    let path = polygon(&[
        (2.0, 2.0),
        (2.0, 19.0),
        (6.2, 15.2),
        (9.0, 21.5),
        (11.6, 20.4),
        (8.9, 14.3),
        (14.5, 14.3),
    ]);
    let t = Transform::from_scale(SCALE, SCALE);
    let body = layer(w, h, |p| {
        p.fill_path(&path, &paint(gray(fill, 1.0)), FillRule::Winding, t, None);
    });
    let outline = layer(w, h, |p| {
        let s = Stroke {
            width: 1.3,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        p.stroke_path(&path, &paint(gray(stroke, 1.0)), &s, t, None);
    });
    let mut out = shadow(&body, 1.6, 0.6, 0.45);
    out.draw_over(&body);
    out.draw_over(&outline);
    out.to_image()
}

// ---------------------------------------------------------------------------------------------
// The drawn cursor set

/// `w × h` at `(x, y)`, corners rounded by `r` (points).
fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.5523 * r;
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
    pb.finish().expect("valid path")
}

/// A double-headed horizontal arrow across a 24-point box, turned `degrees` about its centre.
fn double_arrow(degrees: f32) -> Path {
    let arrow = polygon(&[
        (3.5, 12.0),
        (8.5, 7.0),
        (8.5, 10.6),
        (15.5, 10.6),
        (15.5, 7.0),
        (20.5, 12.0),
        (15.5, 17.0),
        (15.5, 13.4),
        (8.5, 13.4),
        (8.5, 17.0),
    ]);
    arrow
        .transform(Transform::from_rotate_at(degrees, 12.0, 12.0))
        .expect("turned")
}

/// The pieces of `kind`'s picture, filled together, and marks drawn over them in the edge
/// colour (the hand's finger gaps, the no-entry slash).
fn set_parts(kind: CursorKind) -> (Vec<Path>, Vec<Path>) {
    match kind {
        CursorKind::Arrow => (
            vec![polygon(&[
                (2.0, 2.0),
                (2.0, 19.0),
                (6.2, 15.2),
                (9.0, 21.5),
                (11.6, 20.4),
                (8.9, 14.3),
                (14.5, 14.3),
            ])],
            Vec::new(),
        ),
        CursorKind::Pointer => {
            // A hand pointing up: the index finger, three folded fingers, the palm and the
            // thumb reaching out to the left.
            let thumb = round_rect(4.6, 11.8, 6.0, 3.2, 1.6)
                .transform(Transform::from_rotate_at(38.0, 8.0, 13.4))
                .expect("thumb");
            (
                vec![
                    round_rect(8.0, 1.6, 3.0, 13.0, 1.5),
                    round_rect(11.0, 7.4, 3.0, 8.0, 1.5),
                    round_rect(14.0, 8.2, 3.0, 7.6, 1.5),
                    round_rect(17.0, 9.6, 2.7, 7.0, 1.35),
                    round_rect(8.0, 11.4, 11.7, 9.6, 3.2),
                    round_rect(9.6, 18.4, 8.6, 4.0, 1.2),
                    thumb,
                ],
                [(11.0, 10.2, 13.4), (14.0, 11.0, 13.6), (17.0, 12.2, 14.2)]
                    .iter()
                    .map(|&(x, y0, y1)| round_rect(x - 0.35, y0, 0.7, y1 - y0, 0.35))
                    .collect(),
            )
        }
        CursorKind::Text => (
            vec![
                round_rect(5.25, 3.5, 1.5, 17.0, 0.4),
                round_rect(2.8, 3.0, 6.4, 1.5, 0.6),
                round_rect(2.8, 19.5, 6.4, 1.5, 0.6),
            ],
            Vec::new(),
        ),
        CursorKind::Crosshair => (
            vec![
                round_rect(11.25, 2.5, 1.5, 19.0, 0.4),
                round_rect(2.5, 11.25, 19.0, 1.5, 0.4),
            ],
            Vec::new(),
        ),
        CursorKind::ResizeEw => (vec![double_arrow(0.0)], Vec::new()),
        CursorKind::ResizeNs => (vec![double_arrow(90.0)], Vec::new()),
        CursorKind::ResizeNwse => (vec![double_arrow(45.0)], Vec::new()),
        CursorKind::ResizeNesw => (vec![double_arrow(-45.0)], Vec::new()),
        CursorKind::NotAllowed => {
            let ring = {
                let mut pb = PathBuilder::new();
                pb.push_circle(12.0, 12.0, 8.5);
                pb.push_circle(12.0, 12.0, 6.2);
                pb.finish().expect("ring")
            };
            (
                vec![ring, round_rect(5.6, 10.85, 12.8, 2.3, 0.5)
                    .transform(Transform::from_rotate_at(45.0, 12.0, 12.0))
                    .expect("slash")],
                Vec::new(),
            )
        }
    }
}

/// A drawn set's picture of `kind`: dark with a white edge, or (`light`) the other way round,
/// with the arrow's soft shadow.
fn set_cursor(kind: CursorKind, light: bool) -> Image {
    let (size, _) = kind.geometry();
    let (w, h) = ((size.w as f32 * SCALE) as u32, (size.h as f32 * SCALE) as u32);
    let t = Transform::from_scale(SCALE, SCALE);
    let (fill, edge) = if light { (gray(1.0, 1.0), gray(0.08, 1.0)) } else { (gray(0.05, 1.0), gray(1.0, 1.0)) };
    let (parts, marks) = set_parts(kind);
    // The no-entry ring's hole is even-odd (its first part); everything else fills as drawn.
    let rule = |i: usize| {
        if kind == CursorKind::NotAllowed && i == 0 { FillRule::EvenOdd } else { FillRule::Winding }
    };
    let body = layer(w, h, |p| {
        let s = Stroke {
            width: 2.6,
            line_join: LineJoin::Round,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        for part in &parts {
            p.stroke_path(part, &paint(edge), &s, t, None);
        }
        for (i, part) in parts.iter().enumerate() {
            p.fill_path(part, &paint(fill), rule(i), t, None);
        }
        for mark in &marks {
            p.fill_path(mark, &paint(edge), FillRule::Winding, t, None);
        }
    });
    let mut out = shadow(&body, 1.6, 0.6, 0.45);
    out.draw_over(&body);
    out.to_image()
}

/// What a recorded cursor picture shows, from the shape of what's drawn and where its hotspot
/// sits in it: the arrow points from its top left, the hand from the top of its finger, the
/// text beam is tall and thin around its middle, resize arrows are long and thin, a crosshair
/// is a thin cross. Anything else counts as an arrow.
pub fn classify(image: &Image, hotspot_px: (f64, f64)) -> CursorKind {
    let (w, h) = (image.width as usize, image.height as usize);
    let solid = |x: usize, y: usize| image.bytes[(y * w + x) * 4 + 3] >= 128;
    let (mut x0, mut y0, mut x1, mut y1, mut n) = (w, h, 0, 0, 0usize);
    for y in 0..h {
        for x in 0..w {
            if solid(x, y) {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                n += 1;
            }
        }
    }
    if n == 0 {
        return CursorKind::Arrow;
    }
    let (bw, bh) = ((x1 - x0 + 1) as f64, (y1 - y0 + 1) as f64);
    let fx = (hotspot_px.0 - x0 as f64) / bw;
    let fy = (hotspot_px.1 - y0 as f64) / bh;
    let fill = n as f64 / (bw * bh);
    let centred = (0.3..=0.7).contains(&fx) && (0.3..=0.7).contains(&fy);
    let aspect = bw / bh;
    // A text beam is widest right at its top (the serif); an up-and-down arrow at the base of
    // its head, further down.
    let width_at = |y: usize| (x0..=x1).filter(|&x| solid(x, y)).count();
    let half = y0 + (y1 - y0) / 2;
    let widest = (y0..=half).max_by_key(|&y| (width_at(y), std::cmp::Reverse(y))).unwrap_or(y0);
    let serif = (widest - y0) as f64 / bh < 0.2;
    if centred && aspect < 0.8 && serif {
        CursorKind::Text
    } else if centred && aspect > 1.4 {
        CursorKind::ResizeEw
    } else if centred && aspect < 0.72 {
        CursorKind::ResizeNs
    } else if centred && fill < 0.3 && (0.8..1.25).contains(&aspect) {
        CursorKind::Crosshair
    } else if fy < 0.15 && (0.15..0.6).contains(&fx) && (0.6..1.2).contains(&aspect) {
        CursorKind::Pointer
    } else {
        CursorKind::Arrow
    }
}

/// A soft, rounded pointer without a tail.
fn minimal() -> Image {
    let (w, h) = ((18.0 * SCALE) as u32, (24.0 * SCALE) as u32);
    let path = polygon(&[(2.0, 2.0), (3.2, 17.5), (7.4, 12.8), (13.6, 12.4)]);
    let t = Transform::from_scale(SCALE, SCALE);
    let thick = Stroke {
        width: 2.6,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let dark = gray(0.1, 1.0);
    let body = layer(w, h, |p| {
        p.fill_path(&path, &paint(dark), FillRule::Winding, t, None);
        p.stroke_path(&path, &paint(dark), &thick, t, None);
    });
    // A thin white line along both edges of the thick dark stroke.
    let edges = path.stroke(&thick, SCALE).expect("stroke outline");
    let highlight = layer(w, h, |p| {
        let s = Stroke {
            width: 1.4,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        p.stroke_path(&edges, &paint(gray(1.0, 1.0)), &s, t, None);
    });
    let mut out = shadow(&body, 2.2, 0.8, 0.35);
    out.draw_over(&body);
    out.draw_over(&highlight);
    out.to_image()
}

/// A dark translucent disc with a white ring, 128 px.
fn dot() -> Image {
    let n = 128;
    let disc = layer(n, n, |p| {
        let r = Rect::from_xywh(10.0, 10.0, 108.0, 108.0).expect("rect");
        p.fill_path(
            &PathBuilder::from_oval(r).expect("oval"),
            &paint(gray(0.08, 0.85)),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
        let ring = Rect::from_xywh(14.0, 14.0, 100.0, 100.0).expect("rect");
        let s = Stroke {
            width: 8.0,
            ..Stroke::default()
        };
        p.stroke_path(
            &PathBuilder::from_oval(ring).expect("oval"),
            &paint(gray(1.0, 0.95)),
            &s,
            Transform::identity(),
            None,
        );
    });
    disc.to_image()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(image: &Image, x: u32, y: u32) -> u8 {
        image.bytes[((y * image.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn built_ins_draw() {
        for id in [CURSOR_ARROW, CURSOR_ARROW_LIGHT, CURSOR_MINIMAL, CURSOR_DOT] {
            let image = built_in(id).unwrap();
            assert!(image.bytes.chunks(4).any(|p| p[3] > 200), "{id}");
        }
        assert!(built_in(5).is_none());
    }

    #[test]
    fn arrow_shape_and_colours() {
        let a = built_in(CURSOR_ARROW).unwrap();
        assert_eq!((a.width, a.height), (144, 192));
        // Inside the body (a point well within the polygon): dark and opaque.
        let o = ((80 * a.width + 30) * 4) as usize;
        assert!(a.bytes[o] < 30 && a.bytes[o + 3] == 255);
        // Right of the tip, outside: transparent.
        assert_eq!(alpha(&a, 140, 10), 0);
        // The light arrow inverts the body.
        let light = built_in(CURSOR_ARROW_LIGHT).unwrap();
        assert!(light.bytes[o] > 230);
    }

    #[test]
    fn the_drawn_set_reads_as_itself() {
        use screenshark_core::scene::set_cursor_id;
        // The kinds a recording's cursors are told apart into.
        for kind in [
            CursorKind::Arrow,
            CursorKind::Pointer,
            CursorKind::Text,
            CursorKind::ResizeEw,
            CursorKind::ResizeNs,
        ] {
            for light in [false, true] {
                let image = built_in(set_cursor_id(light, kind)).unwrap();
                let (_, hot) = kind.geometry();
                let hot = (hot.x * f64::from(SCALE), hot.y * f64::from(SCALE));
                assert_eq!(classify(&image, hot), kind, "{kind:?} light {light}");
            }
        }
    }

    #[test]
    fn visible_heights() {
        let heights = built_in_visible_heights();
        // The four styles and the two drawn sets.
        assert_eq!(heights.len(), 4 + 2 * CursorKind::ALL.len());
        for (id, f) in heights {
            assert!((0.5..=1.0).contains(&f), "{id}: {f}");
        }
        // The arrow spans 2…21.5 pt of 24 plus outline and shadow: a bit over 0.8.
        let arrow = visible_height_fraction(&built_in(CURSOR_ARROW).unwrap());
        assert!((0.8..0.9).contains(&arrow), "{arrow}");
    }
}
