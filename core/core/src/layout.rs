//! Output size, camera layout, silences and face tracks.

use crate::geometry::{Point, Rect, Size, clamp, padding_inset};
use crate::model::{AspectChoice, CameraLayout, CameraLayoutRange, CameraStyle, Project};
use crate::motion::holding_zoom;
use crate::spring::{AnimatedScalar, Lerp, SampledTrack, SpringConfig};
use crate::timeline::TimeRange;

/// Width / height of the stage for a recording of size `screen`.
pub fn stage_aspect(screen: Size, aspect: AspectChoice, padding: f64) -> f64 {
    if let Some(r) = aspect.ratio() {
        return r;
    }
    let m = screen.w.min(screen.h) * padding.abs();
    (screen.w + 2.0 * m) / (screen.h + 2.0 * m).max(1.0)
}

/// The output's width / height for an automatic aspect when the camera splits the frame by
/// default (Screen Studio's `Ao`): 16:9 when the camera's column would be between 0.4 and 16/9
/// of the height there; otherwise wide enough for the screen and a 9:16 camera, 1–2.4.
/// `padding` is the split's (0 when it fills the frame).
pub fn split_stage_aspect(screen_aspect: f64, padding: f64) -> f64 {
    let pad = padding * 1080.0;
    let h = 1080.0 - 2.0 * pad;
    let camera = (1920.0 - 3.0 * pad - screen_aspect * h) / h;
    if (0.4..=16.0 / 9.0).contains(&camera) {
        return 16.0 / 9.0;
    }
    let p = padding * 1000.0;
    let w = p + screen_aspect * 1000.0 + p + 9.0 / 16.0 * 1000.0 + p;
    clamp(w / (1000.0 + 2.0 * p), 1.0, 2.4)
}

/// Largest output width in pixels.
pub const MAX_OUTPUT_WIDTH: u32 = 3840;
/// Largest output height in pixels.
pub const MAX_OUTPUT_HEIGHT: u32 = 2160;

fn even(v: f64) -> u32 {
    let r = v.round() as i64;
    (r / 2 * 2).max(2) as u32
}

/// Even pixel dimensions `(w, h)` for an aspect ratio and nominal height.
pub fn output_size(ratio: f64, height: f64) -> (u32, u32) {
    let (mut w, mut h) = if ratio >= 1.0 {
        let h = even(height);
        (even(f64::from(h) * ratio), h)
    } else {
        let w = even(height);
        (w, even(f64::from(w) / ratio))
    };
    if w > MAX_OUTPUT_WIDTH || h > MAX_OUTPUT_HEIGHT {
        let (fw, fh) = (f64::from(w), f64::from(h));
        let s = (f64::from(MAX_OUTPUT_WIDTH) / fw).min(f64::from(MAX_OUTPUT_HEIGHT) / fh);
        w = even(fw * s);
        h = even(fh * s);
    }
    (w, h)
}

/// Where the screen and camera are, normalized to the output.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutState {
    /// Region the screen card is fitted into.
    pub screen_area: Rect,
    pub screen_opacity: f64,
    pub camera_rect: Rect,
    /// The camera's corner radius, in output heights: its roundness times its shorter side at
    /// rest, so it stays put while the camera shrinks for a zoom or as it hides.
    pub camera_roundness: f64,
    pub camera_opacity: f64,
    /// 1 = the person is cut out from their background.
    pub camera_cutout: f64,
    /// 1 = the screen covers its area, cropped to it (a split screen), 0 = fits in it.
    pub screen_cover: f64,
}

impl LayoutState {
    /// The thirteen components in their canonical order.
    pub fn to_array(&self) -> [f64; 13] {
        let (s, c) = (self.screen_area, self.camera_rect);
        [
            s.x,
            s.y,
            s.w,
            s.h,
            self.screen_opacity,
            c.x,
            c.y,
            c.w,
            c.h,
            self.camera_roundness,
            self.camera_opacity,
            self.camera_cutout,
            self.screen_cover,
        ]
    }

    /// Builds a state from its thirteen components.
    pub fn from_array(a: [f64; 13]) -> Self {
        Self {
            screen_area: Rect::new(a[0], a[1], a[2], a[3]),
            screen_opacity: a[4],
            camera_rect: Rect::new(a[5], a[6], a[7], a[8]),
            camera_roundness: a[9],
            camera_opacity: a[10],
            camera_cutout: a[11],
            screen_cover: a[12],
        }
    }
}

impl Lerp for LayoutState {
    fn lerp(a: &Self, b: &Self, u: f64) -> Self {
        let (a, b) = (a.to_array(), b.to_array());
        Self::from_array(std::array::from_fn(|i| f64::lerp(&a[i], &b[i], u)))
    }
}

const FULL: Rect = Rect::new(0.0, 0.0, 1.0, 1.0);

/// How far the overlay sits from the edge, between tight (0) and the frame padding (1).
const OVERLAY_PADDING: f64 = 0.5;
/// Scale of a hidden camera.
const HIDDEN_SCALE: f64 = 0.9;
/// A split camera thinner than this (width / height, side by side) becomes this wide.
const SPLIT_THIN: (f64, f64) = (0.4, 0.5);
/// A stacked split camera wider than this (width / height) becomes this wide.
const SPLIT_FLAT: (f64, f64) = (2.5, 2.5);

/// The stage a layout is placed on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutStage {
    /// Output width / height.
    pub aspect: f64,
    /// Frame padding ratio.
    pub padding: f64,
    /// Width / height of the recording as framed.
    pub screen_aspect: f64,
    /// Width / height of the webcam's video, when known (a cut-out camera keeps it).
    pub camera_aspect: Option<f64>,
}

/// What the zooms are doing to the layout: any zoom is on (a split gives way to a floating
/// camera), and whether the screen is moving for one (the camera shrinks for it).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Zoomed {
    pub any: bool,
    pub moving: bool,
}

impl Zoomed {
    /// Both, or neither.
    pub fn both(on: bool) -> Self {
        Self { any: on, moving: on }
    }
}

/// What a layout item overrides of the camera style.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Placement {
    /// Overlay position.
    pub position: Option<Point>,
    /// Cut-out horizontal anchor.
    pub cutout_x: Option<f64>,
}

/// `r` scaled by `k` about the point `o` of it (0…1 each way), which stays put.
fn scaled_about(r: Rect, k: f64, o: Point) -> Rect {
    let (w, h) = (r.w * k, r.h * k);
    Rect::new(r.x + (r.w - w) * o.x, r.y + (r.h - h) * o.y, w, h)
}

/// A `ratio` (width / height) rect whose longer edge is `side`.
fn sized(ratio: f64, side: f64) -> (f64, f64) {
    if ratio >= 1.0 {
        (side, side / ratio)
    } else {
        (side * ratio, side)
    }
}

/// The overlay camera in stage units (the output is `aspect` × 1).
fn overlay_rect(st: &LayoutStage, ratio: f64, size: f64, position: Point, zoomed: bool) -> Rect {
    let stage = Rect::new(0.0, 0.0, st.aspect, 1.0);
    let pad = 0.025 + (st.padding.max(0.1) - 0.025) * OVERLAY_PADDING;
    let area = stage.inset(padding_inset(stage, pad * if zoomed { 0.5 } else { 1.0 }));
    let (w, h) = sized(ratio, stage.w.min(stage.h) * size);
    Rect::new(
        area.x + (area.w - w) * position.x,
        area.y + (area.h - h) * position.y,
        w,
        h,
    )
}

/// A split screen in stage units: the screen's region, the camera, whether they sit side by
/// side, and whether the camera comes first (left / top).
fn split_rects(camera: &CameraStyle, st: &LayoutStage) -> (Rect, Rect, bool, bool) {
    let split = &camera.split;
    let stage = Rect::new(0.0, 0.0, st.aspect, 1.0);
    let horizontal = st.aspect >= 1.0;
    let pad = if split.padded { st.padding } else { 0.0 };
    let gap = padding_inset(stage, pad);
    let area = stage.inset(gap);
    let (len, cross) = if horizontal {
        (area.w, area.h)
    } else {
        (area.h, area.w)
    };
    let room = (len - gap).max(0.0);
    let mut cam_len = match split.screen_share {
        Some(r) => room * (1.0 - r),
        None if !horizontal => room * 0.5,
        None => {
            // The screen keeps its own shape at full height (it's cropped to what's left
            // once the camera has its share).
            room - cross * st.screen_aspect
        }
    };
    if horizontal && cam_len <= SPLIT_THIN.0 * cross {
        cam_len = SPLIT_THIN.1 * cross;
    } else if !horizontal && cross >= SPLIT_FLAT.0 * cam_len {
        cam_len = cross / SPLIT_FLAT.1;
    }
    let cam_len = cam_len.min(room);
    let screen_len = room - cam_len;
    let first = split.flip;
    let (screen_at, cam_at) = if first {
        (cam_len + gap, 0.0)
    } else {
        (0.0, screen_len + gap)
    };
    let (screen, cam) = if horizontal {
        (
            Rect::new(area.x + screen_at, area.y, screen_len, cross),
            Rect::new(area.x + cam_at, area.y, cam_len, cross),
        )
    } else {
        (
            Rect::new(area.x, area.y + screen_at, cross, screen_len),
            Rect::new(area.x, area.y + cam_at, cross, cam_len),
        )
    };
    (screen, cam, horizontal, first)
}

/// Where a layout settles: `layout` is shown (Hidden reads as the overlay), `hidden` fades the
/// camera out in place.
fn place(
    layout: CameraLayout,
    camera: &CameraStyle,
    st: &LayoutStage,
    at: Placement,
    zoom: Zoomed,
    hidden: bool,
) -> LayoutState {
    let zoomed = zoom.moving;
    let (w_out, h_out) = (st.aspect, 1.0);
    let norm = |r: Rect| Rect::new(r.x / w_out, r.y / h_out, r.w / w_out, r.h / h_out);
    let m = w_out.min(h_out);
    let overlay = |ratio: f64, size: f64, scale: f64, position: Point| {
        overlay_rect(st, ratio, size * scale, position, zoomed)
    };
    let mut cover = 0.0;
    let (screen, cam, roundness, cutout) = match layout {
        CameraLayout::Bubble | CameraLayout::Hidden => {
            let scale = if zoomed { camera.zoomed_scale } else { 1.0 };
            let position = at.position.unwrap_or(camera.position);
            let r = overlay(camera.aspect.ratio(), camera.size, scale, position);
            // The radius of the camera at rest, kept as it shrinks for a zoom.
            (FULL, r, camera.roundness * r.w.min(r.h) / scale, 0.0)
        }
        CameraLayout::Fullscreen => (FULL, Rect::new(0.0, 0.0, w_out, h_out), 0.0, 0.0),
        CameraLayout::Cutout => {
            let cut = &camera.cutout;
            let scale = if zoomed { cut.zoomed_scale } else { 1.0 };
            // The webcam's own shape (Screen Studio's source aspect), else the overlay's.
            let ratio = st.camera_aspect.unwrap_or_else(|| camera.aspect.ratio());
            let (w, h) = sized(ratio, m * clamp(cut.size, 0.2, 1.0) * scale);
            let i = padding_inset(Rect::new(0.0, 0.0, w_out, h_out), st.padding);
            let x = at.cutout_x.unwrap_or(cut.x);
            let r = Rect::new(i + (w_out - 2.0 * i - w) * x, h_out - h, w, h);
            (FULL, r, 0.0, 1.0)
        }
        CameraLayout::SideBySide => {
            let (screen, cam, horizontal, first) = split_rects(camera, st);
            if zoom.any || hidden {
                // Under any zoom (a loupe too) or hidden, the screen takes the frame and the
                // camera floats over it on its own side, as far in as the split's padding says.
                let ratio = clamp(cam.w / cam.h.max(1e-9), 9.0 / 16.0, 16.0 / 9.0);
                let position = match (horizontal, first) {
                    (true, true) => Point::new(0.0, 1.0),
                    (false, true) => Point::new(1.0, 0.0),
                    _ => Point::new(1.0, 1.0),
                };
                let own = LayoutStage {
                    padding: if camera.split.padded { st.padding } else { 0.0 },
                    ..*st
                };
                let r = overlay_rect(&own, ratio, 0.5, position, zoomed);
                (FULL, r, camera.roundness * r.w.min(r.h), 0.0)
            } else {
                // The screen area is inset by the frame padding later; widen it so that lands
                // on the split.
                let screen = screen.inset(-screen.w.min(screen.h) * st.padding.abs());
                let roundness = if camera.split.padded {
                    camera.roundness * cam.w.min(cam.h)
                } else {
                    0.0
                };
                cover = 1.0;
                (norm(screen), cam, roundness, 0.0)
            }
        }
    };
    // Hiding, the camera shrinks toward where it sits on the frame (a corner camera toward
    // its corner), as Screen Studio's does.
    let cam = if hidden {
        let o = Point::new(
            clamp(cam.mid_x() / w_out, 0.0, 1.0),
            clamp(cam.mid_y() / h_out, 0.0, 1.0),
        );
        scaled_about(cam, HIDDEN_SCALE, o)
    } else {
        cam
    };
    LayoutState {
        screen_area: screen,
        screen_opacity: 1.0,
        camera_rect: norm(cam),
        camera_roundness: roundness,
        camera_opacity: if hidden { 0.0 } else { 1.0 },
        camera_cutout: cutout,
        screen_cover: cover,
    }
}

/// The layout a camera layout mode settles to, with the default layout as every neighbour.
///
/// `aspect` is the output width / height.
pub fn layout_target(
    layout: CameraLayout,
    camera: &CameraStyle,
    has_camera: bool,
    aspect: f64,
    padding: f64,
    zoomed: bool,
) -> LayoutState {
    let st = LayoutStage {
        aspect,
        padding,
        screen_aspect: aspect,
        camera_aspect: None,
    };
    let hide = !has_camera || !camera.is_visible;
    let neighbour = shown_layout(camera.default_layout);
    resolve(
        layout,
        Placement::default(),
        (neighbour, Placement::default()),
        camera,
        &st,
        Zoomed::both(zoomed),
        hide,
    )
}

/// `layout` if it shows the camera beside the screen, else the overlay.
fn shown_layout(layout: CameraLayout) -> CameraLayout {
    match layout {
        CameraLayout::Fullscreen | CameraLayout::Hidden => CameraLayout::Bubble,
        l => l,
    }
}

/// The settled layout of an item: a full-screen camera grows over the neighbour's screen, and
/// "Hide camera" hides it where the neighbour has it.
fn resolve(
    layout: CameraLayout,
    at: Placement,
    neighbour: (CameraLayout, Placement),
    camera: &CameraStyle,
    st: &LayoutStage,
    zoomed: Zoomed,
    hide: bool,
) -> LayoutState {
    match layout {
        CameraLayout::Hidden => place(neighbour.0, camera, st, neighbour.1, zoomed, true),
        CameraLayout::Fullscreen if !hide => {
            let behind = place(neighbour.0, camera, st, neighbour.1, zoomed, false);
            LayoutState {
                screen_area: behind.screen_area,
                ..place(layout, camera, st, at, zoomed, false)
            }
        }
        CameraLayout::Fullscreen => place(neighbour.0, camera, st, neighbour.1, zoomed, true),
        l => place(l, camera, st, at, zoomed, hide),
    }
}

/// The default screen-movement spring, which layouts follow unless it's changed.
pub const LAYOUT_SPRING: SpringConfig = SpringConfig::new(125.0, 12.0, 1.5);
/// Spring while the camera is hidden, and for a moment after.
pub const LAYOUT_HIDDEN_SPRING: SpringConfig = SpringConfig::new(530.0, 40.0, 1.0);
/// How long the stiffer spring lasts after the camera was hidden (s).
const HIDDEN_SPRING_HOLD: f64 = 0.2;
/// Layout springs run in 1080p pixels, so their precision means the same as for the screen.
const SPRING_UNIT: f64 = 1080.0;
/// Sample rate of layout tracks (Hz).
pub const LAYOUT_TRACK_RATE: f64 = 60.0;

/// Builds the animated layout over source time.
///
/// `aspect` is the output width / height, `screen_aspect` the framed recording's; `hidden` the
/// ranges where the camera hides.
pub fn layout_track(
    project: &Project,
    padding: f64,
    duration: f64,
    has_camera: bool,
    aspect: f64,
    screen_aspect: f64,
    camera_aspect: Option<f64>,
    hidden: &[TimeRange],
) -> SampledTrack<LayoutState> {
    let camera = &project.style.camera;
    let st = LayoutStage {
        aspect,
        padding,
        screen_aspect,
        camera_aspect,
    };
    let hide = !has_camera || !camera.is_visible;
    let mut ranges: Vec<_> = project
        .camera_layouts
        .iter()
        .filter(|r| r.is_enabled)
        .collect();
    ranges.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let at = |r: &CameraLayoutRange| Placement {
        position: r.position,
        cutout_x: r.cutout_x,
    };
    let range_at = |t: f64| ranges.iter().find(|r| r.start <= t && t < r.end).copied();
    let item_at = |t: f64| {
        range_at(t).map_or((camera.default_layout, Placement::default()), |r| {
            (r.layout, at(r))
        })
    };
    // The layout beside an item: the one before it in its first half, after it in its second,
    // whatever it is (Screen Studio doesn't skip a full-screen or hidden neighbour: hiding next
    // to a full-screen camera fades that full-frame camera).
    let neighbour = |range: Option<&CameraLayoutRange>, t: f64| {
        let Some(r) = range else {
            return (shown_layout(camera.default_layout), Placement::default());
        };
        let probe = if t < (r.start + r.end) / 2.0 {
            r.start - 1e-3
        } else {
            r.end
        };
        item_at(probe)
    };
    let goal = |t: f64| {
        let range = range_at(t);
        let (mut layout, placement) = item_at(t);
        let silent = hidden.iter().any(|h| h.lo <= t && t <= h.hi);
        if silent && layout != CameraLayout::Fullscreen {
            layout = CameraLayout::Hidden;
        }
        let moving = holding_zoom(t, project).is_some();
        let zoomed = Zoomed {
            any: moving || project.zooms.iter().any(|z| z.is_enabled && z.contains(t)),
            moving,
        };
        let state = resolve(
            layout,
            placement,
            neighbour(range, t),
            camera,
            &st,
            zoomed,
            hide,
        );
        (state, state.camera_opacity == 0.0)
    };
    if !has_camera {
        return SampledTrack::sample(0.0, duration.max(0.1), LAYOUT_TRACK_RATE, |t| goal(t).0);
    }
    // The screen-movement spring the user chose (Screen Studio's camera follows it too).
    let base: SpringConfig = project.style.zoom.spring.into();
    let start = goal(0.0).0.to_array();
    let mut springs = start.map(|v| AnimatedScalar::new(v * SPRING_UNIT, base));
    let mut hidden_at = f64::NEG_INFINITY;
    SampledTrack::sample(0.0, duration.max(0.1), LAYOUT_TRACK_RATE, |t| {
        let (g, is_hidden) = goal(t);
        if is_hidden {
            hidden_at = t;
        }
        let config = if t - hidden_at <= HIDDEN_SPRING_HOLD {
            LAYOUT_HIDDEN_SPRING
        } else {
            base
        };
        for (s, target) in springs.iter_mut().zip(g.to_array()) {
            s.set_config(config);
            s.set_target(target * SPRING_UNIT);
            s.advance(1000.0 / LAYOUT_TRACK_RATE);
        }
        LayoutState::from_array(springs.each_ref().map(|s| s.value() / SPRING_UNIT))
    })
}

/// Default RMS window (s).
pub const RMS_WINDOW: f64 = 0.05;
/// Default quiet threshold relative to the peak level.
pub const SILENCE_THRESHOLD: f64 = 0.1;

/// RMS level of one chunk of samples: `sqrt(Σ v² / n)`.
pub fn rms(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    (sum / samples.len() as f64).sqrt()
}

/// Quiet stretches in a list of RMS levels, one level per `window` seconds.
pub fn silences(levels: &[f64], window: f64, threshold: f64) -> Vec<TimeRange> {
    if levels.is_empty() {
        return Vec::new();
    }
    let count = levels.len() as f64;
    let peak = levels.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if peak <= 0.0 {
        return vec![TimeRange::new(0.0, count * window)];
    }
    let limit = peak * threshold;
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    for (j, &level) in levels.iter().enumerate() {
        if level < limit {
            run_start.get_or_insert(j);
        } else if let Some(i) = run_start.take() {
            out.push(TimeRange::new(i as f64 * window, j as f64 * window));
        }
    }
    if let Some(i) = run_start {
        out.push(TimeRange::new(i as f64 * window, count * window));
    }
    out
}

/// Ranges during which the camera hides for silences at least `minimum` long.
pub fn hidden_ranges(silences: &[TimeRange], minimum: f64) -> Vec<TimeRange> {
    if minimum <= 0.0 {
        return Vec::new();
    }
    silences
        .iter()
        .filter(|s| s.hi - s.lo >= minimum)
        .filter_map(|s| {
            let (lo, hi) = (s.lo + 0.5, s.hi - 0.5);
            (lo < hi).then_some(TimeRange::new(lo, hi))
        })
        .collect()
}

/// A face position in the camera frame at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceSample {
    pub t: f64,
    /// Normalized to the camera frame, top-left origin.
    pub position: Point,
}

/// Face positions over time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FaceTrack {
    pub samples: Vec<FaceSample>,
}

/// Default smoothing window for face tracks (s).
pub const FACE_SMOOTHING_WINDOW: f64 = 0.3;

impl FaceTrack {
    /// A track whose positions are averaged over `window` seconds around each sample.
    pub fn smoothed(&self, window: f64) -> FaceTrack {
        let half = window / 2.0;
        let samples = self
            .samples
            .iter()
            .map(|s| {
                let (mut sx, mut sy, mut n) = (0.0, 0.0, 0usize);
                for o in self.samples.iter().filter(|o| (o.t - s.t).abs() <= half) {
                    sx += o.position.x;
                    sy += o.position.y;
                    n += 1;
                }
                FaceSample {
                    t: s.t,
                    position: Point::new(sx / n as f64, sy / n as f64),
                }
            })
            .collect();
        FaceTrack { samples }
    }

    /// Where the face is at time `t`.
    pub fn focus_at(&self, t: f64) -> Point {
        let Some(first) = self.samples.first() else {
            return Point::new(0.5, 0.33);
        };
        let Some(i) = self.samples.iter().rposition(|s| s.t <= t) else {
            return first.position;
        };
        if i + 1 == self.samples.len() {
            return self.samples[i].position;
        }
        let (a, b) = (self.samples[i], self.samples[i + 1]);
        let u = (t - a.t) / (b.t - a.t).max(1e-6);
        Point::lerp(&a.position, &b.position, u)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: f64 = 16.0 / 9.0;

    fn stage(screen_aspect: f64) -> LayoutStage {
        LayoutStage {
            aspect: WIDE,
            padding: 0.1,
            screen_aspect,
            camera_aspect: None,
        }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// In stage units (the output is `WIDE` × 1).
    fn unnorm(r: Rect) -> Rect {
        Rect::new(r.x * WIDE, r.y, r.w * WIDE, r.h)
    }

    #[test]
    fn overlay_sits_in_the_padded_corner() {
        let camera = CameraStyle::default();
        let s = place(CameraLayout::Bubble, &camera, &stage(1.6), Placement::default(), Zoomed::both(false), false);
        // Half the way to the frame padding: 0.025 + (0.1 − 0.025) × 0.5.
        let i = (1.0 - 1.0 / (1.0 + 2.0 * 0.0625)) / 2.0;
        let r = unnorm(s.camera_rect);
        assert!(near(r.w, 0.5) && near(r.h, 0.5));
        assert!(near(r.max_x(), WIDE - i) && near(r.max_y(), 1.0 - i));
        // The radius: roundness × its shorter side (in output heights).
        assert!(near(s.camera_roundness, 0.15 * 0.5) && s.camera_opacity == 1.0);
        assert_eq!(s.screen_area, FULL);

        // Zoomed: smaller, and half as far from the edge.
        let z = unnorm(place(CameraLayout::Bubble, &camera, &stage(1.6), Placement::default(), Zoomed::both(true), false).camera_rect);
        let iz = (1.0 - 1.0 / (1.0 + 0.0625)) / 2.0;
        assert!(near(z.w, 0.4) && near(z.max_x(), WIDE - iz));

        // A layout item's own position wins.
        let at = Placement {
            position: Some(Point::new(0.0, 0.0)),
            cutout_x: None,
        };
        let r = unnorm(place(CameraLayout::Bubble, &camera, &stage(1.6), at, Zoomed::both(false), false).camera_rect);
        assert!(near(r.x, i) && near(r.y, i));
    }

    #[test]
    fn cutout_stands_on_the_bottom_inside_the_side_padding() {
        let mut camera = CameraStyle::default();
        camera.cutout.x = 0.0;
        let s = place(CameraLayout::Cutout, &camera, &stage(1.6), Placement::default(), Zoomed::both(false), false);
        let i = (1.0 - 1.0 / 1.2) / 2.0;
        let r = unnorm(s.camera_rect);
        assert!(near(r.x, i) && near(r.max_y(), 1.0) && near(r.w, 0.5) && near(r.h, 0.5));
        assert_eq!((s.camera_cutout, s.camera_roundness), (1.0, 0.0));

        let z = unnorm(place(CameraLayout::Cutout, &camera, &stage(1.6), Placement::default(), Zoomed::both(true), false).camera_rect);
        assert!(near(z.h, 0.4) && near(z.max_y(), 1.0));

        let at = Placement {
            position: None,
            cutout_x: Some(1.0),
        };
        let r = unnorm(place(CameraLayout::Cutout, &camera, &stage(1.6), at, Zoomed::both(false), false).camera_rect);
        assert!(near(r.max_x(), WIDE - i));
    }

    #[test]
    fn automatic_split_keeps_the_screen_shape() {
        let camera = CameraStyle::default();
        // 4:3 leaves the camera a usable strip.
        let s = place(CameraLayout::SideBySide, &camera, &stage(4.0 / 3.0), Placement::default(), Zoomed::both(false), false);
        let r = unnorm(s.camera_rect);
        assert!(near(r.x, 4.0 / 3.0) && near(r.w, WIDE - 4.0 / 3.0) && near(r.h, 1.0));
        assert_eq!(s.camera_roundness, 0.0);
        // The screen area, once inset by the frame padding, is the screen's half.
        let a = unnorm(s.screen_area);
        let za = a.inset(padding_inset(a, 0.1));
        assert!(near(za.x, 0.0) && near(za.y, 0.0) && near(za.w, 4.0 / 3.0) && near(za.h, 1.0));

        // 16:10 would leave a sliver, so the camera takes half its height in width.
        let s = place(CameraLayout::SideBySide, &camera, &stage(1.6), Placement::default(), Zoomed::both(false), false);
        let r = unnorm(s.camera_rect);
        assert!(near(r.w, 0.5) && near(r.max_x(), WIDE));
    }

    #[test]
    fn padded_split_leaves_equal_gaps() {
        let mut camera = CameraStyle::default();
        camera.split.padded = true;
        camera.split.screen_share = Some(0.5);
        camera.split.flip = true;
        let s = place(CameraLayout::SideBySide, &camera, &stage(1.6), Placement::default(), Zoomed::both(false), false);
        let g = (1.0 - 1.0 / 1.2) / 2.0;
        let r = unnorm(s.camera_rect);
        let half = (WIDE - 3.0 * g) / 2.0;
        assert!(near(r.x, g) && near(r.y, g) && near(r.w, half) && near(r.h, 1.0 - 2.0 * g));
        let a = unnorm(s.screen_area);
        let za = a.inset(padding_inset(a, 0.1));
        assert!(near(za.x, 2.0 * g + half) && near(za.w, half));
        assert!(near(s.camera_roundness, 0.15 * r.w.min(r.h)));
    }

    #[test]
    fn zoomed_split_floats_the_camera_over_the_screen() {
        let mut camera = CameraStyle::default();
        camera.split.flip = true;
        let s = place(CameraLayout::SideBySide, &camera, &stage(1.6), Placement::default(), Zoomed::both(true), false);
        assert_eq!(s.screen_area, FULL);
        let r = unnorm(s.camera_rect);
        // The 0.5-wide camera, clamped to 9:16, at the bottom left.
        assert!(near(r.w / r.h, 9.0 / 16.0) && near(r.h, 0.5));
        assert!(r.x < 0.1 && r.max_y() > 0.9);
        assert!(near(s.camera_roundness, 0.15 * r.w.min(r.h)));
    }

    #[test]
    fn hidden_camera_shrinks_toward_its_corner() {
        let camera = CameraStyle::default();
        let shown = layout_target(CameraLayout::Bubble, &camera, true, WIDE, 0.1, false);
        let hidden = layout_target(CameraLayout::Hidden, &camera, true, WIDE, 0.1, false);
        assert_eq!(hidden.camera_opacity, 0.0);
        let (a, b) = (shown.camera_rect, hidden.camera_rect);
        assert!(near(b.w, a.w * 0.9));
        // At the bottom right, it shrinks toward there: its far edges barely move.
        assert!(b.max_x() - a.max_x() > -0.02 * a.w && b.mid_x() > a.mid_x());
        assert!(b.mid_y() > a.mid_y());

        // A full-screen camera ignores silences but not the visibility switch.
        let off = CameraStyle {
            is_visible: false,
            ..camera
        };
        let s = layout_target(CameraLayout::Fullscreen, &off, true, WIDE, 0.1, false);
        assert_eq!(s.camera_opacity, 0.0);
    }

    fn track_project(default_layout: CameraLayout, item: CameraLayout) -> Project {
        let mut project = Project::default();
        project.style.camera.default_layout = default_layout;
        project.style.camera.split.screen_share = Some(0.5);
        project.camera_layouts = vec![CameraLayoutRange::new(2.0, 10.0, item)];
        project
    }

    #[test]
    fn fullscreen_camera_grows_over_the_neighbouring_screen() {
        let project = track_project(CameraLayout::SideBySide, CameraLayout::Fullscreen);
        let track = layout_track(&project, 0.1, 12.0, true, WIDE, 1.6, None, &[]);
        let before = track.value_at(1.9);
        for t in [3.0, 9.0] {
            let s = track.value_at(t);
            assert_eq!(s.screen_opacity, 1.0);
            assert!((s.screen_area.w - before.screen_area.w).abs() < 1e-6);
        }
        let s = track.value_at(9.0);
        assert!((s.camera_rect.w - 1.0).abs() < 0.01 && s.camera_rect.x.abs() < 0.01);
    }

    #[test]
    fn hide_camera_item_hides_it_where_the_neighbour_has_it() {
        let project = track_project(CameraLayout::Cutout, CameraLayout::Hidden);
        let track = layout_track(&project, 0.1, 12.0, true, WIDE, 1.6, None, &[]);
        let before = track.value_at(1.9);
        let s = track.value_at(9.0);
        assert!(s.camera_opacity < 0.01);
        assert!((s.camera_cutout - 1.0).abs() < 1e-6);
        assert!((s.camera_rect.mid_x() - before.camera_rect.mid_x()).abs() < 0.01);
        assert!((s.camera_rect.w - before.camera_rect.w * 0.9).abs() < 0.01);
        // And comes back.
        assert!((track.value_at(11.9).camera_opacity - 1.0).abs() < 0.01);
    }

    #[test]
    fn without_a_camera_the_track_does_not_animate() {
        let project = track_project(CameraLayout::SideBySide, CameraLayout::Fullscreen);
        let track = layout_track(&project, 0.1, 12.0, false, WIDE, 1.6, None, &[]);
        assert_eq!(track.value_at(2.0).screen_area, FULL);
        assert_eq!(track.value_at(2.0).camera_opacity, 0.0);
    }

    #[test]
    fn output_size_is_even_and_capped() {
        assert_eq!(output_size(16.0 / 9.0, 1080.0), (1920, 1080));
        assert_eq!(output_size(9.0 / 16.0, 1080.0), (1080, 1920));
        assert_eq!(output_size(32.0 / 9.0, 2160.0), (3840, 1080));
    }
}
