//! Plain 2-D value types and the stage layout rules.

/// A point (or vector) with a top-left origin, y growing downward.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    /// Creates a point.
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Distance between two points.
    pub fn distance(self, other: Point) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

/// A width/height pair.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

impl Size {
    /// Creates a size.
    pub const fn new(w: f64, h: f64) -> Self {
        Self { w, h }
    }
}

/// An axis-aligned rectangle `(x, y, w, h)` with a top-left origin.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// Creates a rect.
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// Left edge.
    pub fn min_x(&self) -> f64 {
        self.x
    }
    /// Top edge.
    pub fn min_y(&self) -> f64 {
        self.y
    }
    /// Right edge.
    pub fn max_x(&self) -> f64 {
        self.x + self.w
    }
    /// Bottom edge.
    pub fn max_y(&self) -> f64 {
        self.y + self.h
    }
    /// Horizontal centre.
    pub fn mid_x(&self) -> f64 {
        self.x + self.w / 2.0
    }
    /// Vertical centre.
    pub fn mid_y(&self) -> f64 {
        self.y + self.h / 2.0
    }
    /// Centre point.
    pub fn mid(&self) -> Point {
        Point::new(self.mid_x(), self.mid_y())
    }

    /// Shrinks the rect by `d` on every side.
    pub fn inset(&self, d: f64) -> Rect {
        Rect::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }

    /// Inclusive containment test.
    pub fn contains_inclusive(&self, p: Point) -> bool {
        self.min_x() <= p.x && p.x <= self.max_x() && self.min_y() <= p.y && p.y <= self.max_y()
    }
}

/// The virtual canvas a frame is composed on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageGeometry {
    /// Stage size in stage units (height is normally 1080).
    pub size: Size,
    /// Padding ratio.
    pub padding: f64,
}

/// `min(max(x, lo), hi)` in exactly that order, as clamping is defined throughout.
///
/// Unlike [`f64::clamp`] this never panics when `lo > hi` (the upper bound wins).
#[allow(clippy::manual_clamp)]
pub fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
    x.max(lo).min(hi)
}

/// How far a rect is inset for a padding ratio `p`.
pub fn padding_inset(rect: Rect, p: f64) -> f64 {
    let s = rect.w.min(rect.h);
    s * (1.0 - 1.0 / (1.0 + 2.0 * p.abs())) / 2.0
}

/// The padded region the recording is fitted into.
pub fn zoom_area(stage: &StageGeometry, area: Rect) -> Rect {
    area.inset(padding_inset(area, stage.padding))
}

fn place_scaled(source: Size, area: Rect, s: f64) -> Rect {
    let w = source.w * s;
    let h = source.h * s;
    Rect::new(area.mid_x() - w / 2.0, area.mid_y() - h / 2.0, w, h)
}

/// Largest rect of the source's aspect that fits inside `area`, centred.
pub fn fit(source: Size, area: Rect) -> Rect {
    if source.w <= 0.0 || source.h <= 0.0 {
        return area;
    }
    let s = (area.w / source.w).min(area.h / source.h);
    place_scaled(source, area, s)
}

/// Smallest rect of the source's aspect that covers `area`, centred.
pub fn cover(source: Size, area: Rect) -> Rect {
    if source.w <= 0.0 || source.h <= 0.0 {
        return area;
    }
    let s = (area.w / source.w).max(area.h / source.h);
    place_scaled(source, area, s)
}

/// Screen Studio's split-screen screen: `source` covering `area` (cropped to it), except it
/// may shrink along the split by up to `1 − keep`, letterboxing that much instead.
pub fn split_cover(source: Size, area: Rect, keep: f64) -> Rect {
    let c = cover(source, area);
    if source.w <= 0.0 || source.h <= 0.0 {
        return c;
    }
    let a = source.w / source.h;
    let (w, h) = if c.w > area.w + 0.5 {
        let h = (area.w / a).max(area.h * keep);
        (h * a, h)
    } else if c.h > area.h + 0.5 {
        let w = (area.h * a).max(area.w * keep);
        (w, w / a)
    } else {
        return c;
    };
    Rect::new(area.mid_x() - w / 2.0, area.mid_y() - h / 2.0, w, h)
}

/// Where `a` and `b` overlap (empty at `a`'s corner if they don't).
pub fn intersection(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Places the screen for a zoom so `anchor` lands on the focus point.
pub fn zoomed_rect(
    initial: Rect,
    za: Rect,
    anchor: Point,
    scale: f64,
    focus: Option<Point>,
) -> Rect {
    let w = initial.w * scale;
    let h = initial.h * scale;
    let f = focus.unwrap_or_else(|| za.mid());
    let mut x = f.x - anchor.x * w;
    let mut y = f.y - anchor.y * h;
    if w > za.w {
        x = clamp(x, za.max_x() - w, za.min_x());
    } else {
        x = za.mid_x() - w / 2.0;
    }
    if h > za.h {
        y = clamp(y, za.max_y() - h, za.min_y());
    } else {
        y = za.mid_y() - h / 2.0;
    }
    Rect::new(x, y, w, h)
}

/// Picks a focus point inside `area` that is not hidden by the camera overlay.
pub fn zoom_focus(area: Rect, camera: Option<Rect>) -> Point {
    let c = area.mid();
    let Some(cam) = camera else { return c };
    if area.w <= 0.0 || area.h <= 0.0 {
        return c;
    }
    let l = cam.min_x().max(area.min_x());
    let t = cam.min_y().max(area.min_y());
    let r = cam.max_x().min(area.max_x());
    let b = cam.max_y().min(area.max_y());
    if l >= r || t >= b {
        return c;
    }
    if l <= area.min_x() && t <= area.min_y() && r >= area.max_x() && b >= area.max_y() {
        return c;
    }
    let k = Rect::new(l, t, r - l, b - t);
    let under = |p: Point| k.contains_inclusive(p);

    let room = |p: Point| -> f64 {
        let mut left = p.x - area.min_x();
        let mut right = area.max_x() - p.x;
        let mut up = p.y - area.min_y();
        let mut down = area.max_y() - p.y;
        if k.min_y() < p.y && p.y < k.max_y() {
            if p.x < k.min_x() {
                right = right.min(k.min_x() - p.x);
            }
            if p.x > k.max_x() {
                left = left.min(p.x - k.max_x());
            }
        }
        if k.min_x() < p.x && p.x < k.max_x() {
            if p.y < k.min_y() {
                down = down.min(k.min_y() - p.y);
            }
            if p.y > k.max_y() {
                up = up.min(p.y - k.max_y());
            }
        }
        left.min(right).min(up).min(down)
    };

    let mut candidates = Vec::with_capacity(5);
    if !under(c) {
        candidates.push(c);
    }
    if t > area.min_y() {
        candidates.push(Point::new(area.mid_x(), (area.min_y() + t) / 2.0));
    }
    if b < area.max_y() {
        candidates.push(Point::new(area.mid_x(), (b + area.max_y()) / 2.0));
    }
    if l > area.min_x() {
        candidates.push(Point::new((area.min_x() + l) / 2.0, area.mid_y()));
    }
    if r < area.max_x() {
        candidates.push(Point::new((r + area.max_x()) / 2.0, area.mid_y()));
    }

    let mut best: Option<(Point, f64, f64)> = None;
    for p in candidates {
        if !area.contains_inclusive(p) || under(p) {
            continue;
        }
        let rm = room(p);
        let dist = p.distance(c);
        let better = match best {
            None => true,
            Some((_, best_room, best_dist)) => {
                if (rm - best_room).abs() > 1e-9 {
                    rm > best_room
                } else {
                    dist < best_dist
                }
            }
        };
        if better {
            best = Some((p, rm, dist));
        }
    }
    best.map_or(c, |(p, _, _)| p)
}

/// The background image rect while zoomed.
pub fn background_rect(stage: Size, zoom: f64, anchor: Point) -> Rect {
    let k = 1.0 + (zoom - 1.0).max(0.0) * 0.125;
    let ax = clamp(anchor.x, 0.0, 1.0);
    let ay = clamp(anchor.y, 0.0, 1.0);
    let x = ax * stage.w * (1.0 - k);
    let y = ay * stage.h * (1.0 - k);
    // The corner floored and the size ceiled on its own, so it never comes up short.
    Rect::new(x.floor(), y.floor(), (stage.w * k).ceil(), (stage.h * k).ceil())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_and_cover_center() {
        let area = Rect::new(0.0, 0.0, 200.0, 100.0);
        assert_eq!(
            fit(Size::new(100.0, 100.0), area),
            Rect::new(50.0, 0.0, 100.0, 100.0)
        );
        assert_eq!(
            cover(Size::new(100.0, 100.0), area),
            Rect::new(0.0, -50.0, 200.0, 200.0)
        );
    }

    #[test]
    fn focus_avoids_camera() {
        let area = Rect::new(0.0, 0.0, 100.0, 100.0);
        let cam = Rect::new(40.0, 40.0, 20.0, 20.0);
        let p = zoom_focus(area, Some(cam));
        assert!(!Rect::new(40.0, 40.0, 20.0, 20.0).contains_inclusive(p));
        assert_eq!(zoom_focus(area, None), Point::new(50.0, 50.0));
    }
}
