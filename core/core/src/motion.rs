//! The per-frame motion simulation.

use crate::geometry::{
    Point, Rect, Size, StageGeometry, background_rect, clamp, cover, fit, split_cover, zoom_area,
    zoom_focus, zoomed_rect,
};
use crate::model::{CameraLayout, Presentation, Project, RotationMode, ZoomMode, ZoomRange};
use crate::pointer::{EventKind, PointerEvent, PointerEvents, RawInput, ZoomGroup};
use crate::rotation::{RotationTrack, TimedPoint, radians};
use crate::spring::{AnimatedScalar, Lerp, SpringConfig};
use crate::timeline::Timeline;

/// Output frame rate of the simulation.
pub const FPS: f64 = 60.0;
/// How early (seconds) a zoom starts easing in when `start_early` is on.
pub const LEAD_IN: f64 = 0.35;

/// Spring used while dragging: `(1000, 40, 1)` fitted into 40 ms.
pub fn drag_spring() -> SpringConfig {
    SpringConfig::new(1000.0, 40.0, 1.0).fit_within(40.0)
}
/// Spring used shortly before a click.
pub const PRE_CLICK_SPRING: SpringConfig = SpringConfig::new(530.0, 40.0, 1.0);
/// How early the cursor heads for a hover highlight (s): about how long the smoothed cursor
/// takes to catch up.
const HOVER_LEAD: f64 = 0.25;
/// Spring for fading the cursor while typing.
pub const TYPING_FADE_SPRING: SpringConfig = SpringConfig::new(600.0, 50.0, 1.0);
/// Spring for ordinary cursor fades and blur.
pub const FADE_SPRING: SpringConfig = SpringConfig::new(340.0, 60.0, 3.0);
/// Spring for tilt rotation.
pub const TILT_SPRING: SpringConfig = SpringConfig::new(120.0, 8.0, 1.0);
/// Spring for follow rotation.
pub const FOLLOW_SPRING: SpringConfig = SpringConfig::new(320.0, 28.0, 1.0);

/// Where the loupe is and how much it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loupe {
    /// Normalized centre.
    pub center: Point,
    /// Visibility 0…1.
    pub amount: f64,
    pub radius: f64,
    pub magnification: f64,
}

impl Default for Loupe {
    fn default() -> Self {
        Self {
            center: Point::new(0.5, 0.5),
            amount: 0.0,
            radius: 0.35,
            magnification: 2.0,
        }
    }
}

/// Everything drawn for one output frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub screen_rect: Rect,
    pub background_rect: Rect,
    /// Normalized to the recording; may leave 0…1.
    pub cursor_hotspot: Point,
    pub cursor_scale: f64,
    /// Radians, clockwise positive.
    pub cursor_rotation: f64,
    pub cursor_opacity: f64,
    pub cursor_blur: f64,
    /// Cursor image index, `-1` = unknown.
    pub cursor_id: i32,
    pub loupe: Loupe,
}

impl Frame {
    /// The frame shown when there is nothing to show.
    pub fn empty(stage: Size) -> Self {
        let full = Rect::new(0.0, 0.0, stage.w, stage.h);
        Self {
            screen_rect: full,
            background_rect: full,
            cursor_hotspot: Point::new(0.0, 0.0),
            cursor_scale: 1.0,
            cursor_rotation: 0.0,
            cursor_opacity: 0.0,
            cursor_blur: 0.0,
            cursor_id: -1,
            loupe: Loupe::default(),
        }
    }

    fn interpolate(a: &Frame, b: &Frame, u: f64) -> Frame {
        let l = |x: f64, y: f64| f64::lerp(&x, &y, u);
        Frame {
            screen_rect: Rect::lerp(&a.screen_rect, &b.screen_rect, u),
            background_rect: Rect::lerp(&a.background_rect, &b.background_rect, u),
            cursor_hotspot: Point::lerp(&a.cursor_hotspot, &b.cursor_hotspot, u),
            cursor_scale: l(a.cursor_scale, b.cursor_scale),
            cursor_rotation: l(a.cursor_rotation, b.cursor_rotation),
            cursor_opacity: l(a.cursor_opacity, b.cursor_opacity),
            cursor_blur: l(a.cursor_blur, b.cursor_blur),
            cursor_id: if u < 0.5 { a.cursor_id } else { b.cursor_id },
            loupe: Loupe {
                center: Point::lerp(&a.loupe.center, &b.loupe.center, u),
                amount: l(a.loupe.amount, b.loupe.amount),
                radius: l(a.loupe.radius, b.loupe.radius),
                magnification: l(a.loupe.magnification, b.loupe.magnification),
            },
        }
    }
}

/// Which classic zoom keeps the screen zoomed at source time `s`.
/// Returns an index into `project.zooms`.
pub fn holding_zoom(s: f64, project: &Project) -> Option<usize> {
    let zooms = &project.zooms;
    let classic = || {
        zooms
            .iter()
            .enumerate()
            .filter(|(_, z)| z.is_enabled && z.presentation == Presentation::Classic)
    };
    if let Some((i, _)) = classic().find(|(_, z)| z.contains(s)) {
        return Some(i);
    }
    if project.style.zoom.start_early
        && !zooms.iter().any(|z| z.is_enabled && z.contains(s))
        && let Some((i, _)) = classic().find(|(_, z)| !z.is_instant && in_lead_in(z, s))
    {
        return Some(i);
    }
    let layout = project
        .camera_layouts
        .iter()
        .find(|l| l.is_enabled && l.start <= s && s <= l.end)?;
    if layout.layout != CameraLayout::Fullscreen {
        return None;
    }
    let mut prev: Option<usize> = None;
    for (i, z) in zooms.iter().enumerate() {
        if z.is_enabled && z.start <= s && prev.is_none_or(|p| z.start > zooms[p].start) {
            prev = Some(i);
        }
    }
    let p = prev?;
    let z = &zooms[p];
    if z.presentation != Presentation::Classic || z.end < layout.start {
        return None;
    }
    (s < layout.start + 0.85 * (layout.end - layout.start)).then_some(p)
}

fn in_lead_in(z: &ZoomRange, s: f64) -> bool {
    z.start - LEAD_IN <= s && s < z.start
}

/// Per-frame goals the animated values move toward.
#[derive(Debug, Clone, Copy)]
struct Targets {
    screen: Rect,
    background: Rect,
    hot: Point,
    scale: f64,
    tilt: f64,
    opacity: f64,
    blur: f64,
    cursor_id: i32,
    cursor_spring: SpringConfig,
    /// The press squeeze's: the mouse spring (Screen Studio's `pressSpring`), not the one
    /// that hurries the cursor to a click.
    press_spring: SpringConfig,
    fade_spring: SpringConfig,
    instant: bool,
    loupe: Loupe,
}

/// Immutable inputs shared by every frame's target computation.
struct Planner<'a, A, C> {
    project: &'a Project,
    timeline: Timeline,
    events: PointerEvents,
    capture: Size,
    stage: StageGeometry,
    area_at: A,
    camera_at: C,
    mouse_spring: Option<SpringConfig>,
    drag: SpringConfig,
    /// Indices into `project.zooms`: enabled zooms, stable-sorted by start.
    zooms: Vec<usize>,
    /// Zoom groups per project zoom (empty for disabled zooms).
    groups: Vec<Vec<ZoomGroup>>,
    resting: Vec<ZoomGroup>,
    first_event_t: f64,
    last_clip_end: f64,
    track: Option<RotationTrack>,
    /// Hover highlights (time, capture point), sorted, when the cursor keeps in sync with
    /// them.
    hovers: Vec<(f64, Point)>,
}

impl<A, C> Planner<'_, A, C>
where
    A: Fn(f64) -> (Rect, f64),
    C: Fn(f64) -> Option<Rect>,
{
    fn find_zoom(&self, s: f64) -> Option<usize> {
        let zooms = &self.project.zooms;
        self.zooms
            .iter()
            .copied()
            .find(|&i| zooms[i].contains(s))
            .or_else(|| {
                if self.project.style.zoom.start_early {
                    self.zooms
                        .iter()
                        .copied()
                        .find(|&i| !zooms[i].is_instant && in_lead_in(&zooms[i], s))
                } else {
                    None
                }
            })
            .or_else(|| holding_zoom(s, self.project))
    }

    fn targets(&self, k: usize, remembered: &Loupe) -> Targets {
        let style = &self.project.style;
        let out = k as f64 / FPS;
        let s = self.timeline.source_time(out);
        let clip = self.timeline.segment_at_output(out).map(|seg| &seg.clip);

        // Screen.
        let (area, covering) = (self.area_at)(s);
        let za = zoom_area(&self.stage, area);
        let mut r0 = if style.zoom.avoid_empty_area {
            cover(self.capture, za)
        } else {
            fit(self.capture, za)
        };
        // A split screen covers its part (Screen Studio crops it there), letterboxing up to
        // 10 % instead when padded.
        if covering > 0.0 {
            let keep = if style.camera.split.padded { 0.9 } else { 1.0 };
            r0 = Rect::lerp(&r0, &split_cover(self.capture, za, keep), covering);
        }
        let mut anchor = self
            .resting
            .iter()
            .rev()
            .find(|g| g.start <= s)
            .map_or(Point::new(0.5, 0.5), |g| g.center);
        let mut zoom_scale = 1.0;
        let mut loupe = None;
        if let Some(zi) = self.find_zoom(s) {
            let zoom = &self.project.zooms[zi];
            let aim = match zoom.mode {
                ZoomMode::Manual(p) => p,
                ZoomMode::FollowCursor => {
                    let groups = &self.groups[zi];
                    groups
                        .iter()
                        .rev()
                        .find(|g| g.start <= s)
                        .or(groups.first())
                        .map_or(Point::new(0.5, 0.5), |g| g.center)
                }
            };
            match zoom.presentation {
                Presentation::Loupe => {
                    let two_pi = 2.0 * std::f64::consts::PI;
                    let drift = Point::new(
                        0.0125 * (two_pi * s / 12.0).sin(),
                        0.0125 * (two_pi * (s + 7.5) / 18.0).cos(),
                    );
                    loupe = Some(Loupe {
                        center: Point::new(
                            clamp(aim.x, 0.0, 1.0) + drift.x,
                            clamp(aim.y, 0.0, 1.0) + drift.y,
                        ),
                        amount: 1.0,
                        radius: zoom.loupe_radius,
                        magnification: zoom.scale.max(1.0),
                    });
                }
                Presentation::Classic => {
                    anchor = aim;
                    zoom_scale = zoom.scale.max(1.0);
                }
            }
        }
        let instant = self.zooms.iter().any(|&i| {
            let z = &self.project.zooms[i];
            z.is_instant
                && z.presentation == Presentation::Classic
                && z.start <= s
                && s <= z.end + 0.05
        });
        let focus = zoom_focus(za, (self.camera_at)(s));
        let screen = zoomed_rect(r0, za, anchor, zoom_scale, Some(focus));
        let background = if zoom_scale > 1.0 {
            background_rect(self.stage.size, zoom_scale, anchor)
        } else {
            Rect::new(0.0, 0.0, self.stage.size.w, self.stage.size.h)
        };

        // Cursor.
        let cs = &style.cursor;
        // Looping hands over events that end with a return to the first one (see
        // `PointerEvents::looped`), so that stop-at-end does not apply.
        let s_c = if cs.stop_movement_at_end > 0.0 && cs.loop_before_end <= 0.0 {
            s.min(self.last_clip_end - cs.stop_movement_at_end)
        } else {
            s
        };
        let e = self.events.effective(s_c, self.mouse_spring.is_some());
        let cw1 = self.capture.w.max(1.0);
        let ch1 = self.capture.h.max(1.0);
        let mut hot = e.map_or(Point::new(0.5, 0.5), |e| Point::new(e.x / cw1, e.y / ch1));
        // Keeping in sync with hovers: something lights up under the mouse shortly — head
        // for it now, so the smoothed cursor is there before the highlight shows.
        if self.mouse_spring.is_some()
            && !clip.is_some_and(|c| c.hide_cursor || c.disable_smoothing)
            && let Some(&(_, p)) = self
                .hovers
                .iter()
                .find(|(t, _)| *t > s_c && *t - s_c <= HOVER_LEAD)
        {
            hot = Point::new(p.x / cw1, p.y / ch1);
        }
        let pressed = e.is_some_and(|e| matches!(e.kind, EventKind::Down | EventKind::Drag));
        let te = s_c.min(self.last_clip_end);
        let cursor_spring = match self.mouse_spring {
            None => SpringConfig::INSTANT,
            Some(_) if clip.is_some_and(|c| c.hide_cursor || c.disable_smoothing) => {
                SpringConfig::INSTANT
            }
            Some(_) if e.is_some_and(|e| e.kind == EventKind::Drag) => self.drag,
            Some(_) if self.events.has_click(te, te + 0.175) => PRE_CLICK_SPRING,
            Some(m) => m,
        };
        let tilt = radians(cs.base_rotation) + self.track.as_ref().map_or(0.0, |t| t.value_at(s_c));
        let typing = self.events.is_typing(s);
        let mut visible =
            cs.is_visible && s >= self.first_event_t && !clip.is_some_and(|c| c.hide_cursor);
        if cs.hide_when_idle
            && let Some(li) = self.events.last_index(s)
            && s - self.events.events[li].t > cs.idle_delay
        {
            visible = false;
        }
        let shown = visible && !typing;

        Targets {
            screen,
            background,
            hot,
            scale: if pressed { 0.9 } else { 1.0 },
            tilt,
            opacity: if shown { 1.0 } else { 0.0 },
            blur: if shown { 0.0 } else { 10.0 },
            // The shape at `s` itself: a click coming up doesn't change it early.
            cursor_id: self
                .events
                .last_index(s_c)
                .map_or(e.map_or(-1, |e| e.cursor), |i| self.events.events[i].cursor),
            cursor_spring,
            press_spring: match self.mouse_spring {
                Some(m) if !clip.is_some_and(|c| c.hide_cursor || c.disable_smoothing) => m,
                _ => SpringConfig::INSTANT,
            },
            fade_spring: if typing {
                TYPING_FADE_SPRING
            } else {
                FADE_SPRING
            },
            instant,
            loupe: loupe.unwrap_or(Loupe {
                amount: 0.0,
                ..*remembered
            }),
        }
    }
}

/// Four animated scalars forming a rect.
struct RectAnim([AnimatedScalar; 4]);

impl RectAnim {
    fn new(r: Rect, config: SpringConfig) -> Self {
        Self([r.x, r.y, r.w, r.h].map(|v| AnimatedScalar::new(v, config)))
    }
    fn value(&self) -> Rect {
        let [x, y, w, h] = &self.0;
        Rect::new(x.value(), y.value(), w.value(), h.value())
    }
    fn retarget(&mut self, r: Rect, config: SpringConfig) {
        for (a, v) in self.0.iter_mut().zip([r.x, r.y, r.w, r.h]) {
            a.set_config(config);
            a.set_target(v);
        }
    }
    fn advance(&mut self, ms: f64) {
        self.0.iter_mut().for_each(|a| a.advance(ms));
    }
}

/// Precomputed frames for a whole project.
#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub frames: Vec<Frame>,
    pub stage_size: Size,
    /// Left presses as the cursor shows them (shakes removed, cut for a loop), by time.
    pub cursor_downs: Vec<PointerEvent>,
}

impl Motion {
    /// Runs the motion simulation.
    ///
    /// `area_at(s)` gives the stage region the screen may use at source time `s` (before padding)
    /// and how much it covers that region rather than fitting in it (a split screen)
    /// and `camera_at(s)` the camera overlay rect, if any.
    pub fn simulate<A, C>(
        input: &RawInput,
        capture: Size,
        project: &Project,
        stage: StageGeometry,
        area_at: A,
        camera_at: C,
    ) -> Motion
    where
        A: Fn(f64) -> (Rect, f64),
        C: Fn(f64) -> Option<Rect>,
    {
        let style = &project.style;
        let events = PointerEvents::prepare(
            input,
            60.0,
            style.cursor.shake_threshold,
            style.cursor.optimize_cursor_changes,
        );
        let timeline = Timeline::new(&project.clips);
        let count = ((timeline.duration * FPS).ceil() + 1.0).max(1.0) as usize;
        let screen_spring: SpringConfig = style.zoom.spring.into();
        let mouse_spring = style.cursor.smoothing.then(|| style.cursor.spring.into());

        let mut zooms: Vec<usize> = (0..project.zooms.len())
            .filter(|&i| project.zooms[i].is_enabled)
            .collect();
        zooms.sort_by(|&a, &b| {
            project.zooms[a]
                .start
                .partial_cmp(&project.zooms[b].start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let groups = project
            .zooms
            .iter()
            .map(|z| {
                if z.is_enabled {
                    events.zoom_groups(
                        z.start,
                        z.end,
                        z.scale,
                        capture,
                        stage.size,
                        style.cursor.smoothing,
                    )
                } else {
                    Vec::new()
                }
            })
            .collect();
        let resting = events.resting_groups(capture, stage.size);
        let first_event_t = events.events.first().map_or(0.0, |e| e.t);
        let last_clip_end = project
            .clips
            .iter()
            .map(|c| c.end)
            .reduce(f64::max)
            .unwrap_or(0.0);
        // The cursor itself (position, clicks, idle hiding, rotation) reads the looped events.
        let events = if style.cursor.loop_before_end > 0.0 {
            let start = timeline.source_time(0.0);
            let tail = (timeline.duration - style.cursor.loop_before_end).max(0.0);
            let cut = timeline.source_time(tail);
            events.looped(start, cut)
        } else {
            events
        };
        let points: Vec<TimedPoint> = events
            .events
            .iter()
            .map(|e| TimedPoint {
                t: e.t,
                x: e.x,
                y: e.y,
            })
            .collect();
        let track = Some(match style.cursor.rotation_mode {
            RotationMode::Follow => RotationTrack::follow(&points),
            RotationMode::Tilt => RotationTrack::tilt(&points, style.cursor.tilt_amount),
        });
        let cursor_downs = events
            .events
            .iter()
            .filter(|e| e.kind == EventKind::Down)
            .copied()
            .collect();

        let planner = Planner {
            project,
            timeline,
            events,
            capture,
            stage,
            area_at,
            camera_at,
            mouse_spring,
            drag: drag_spring(),
            zooms,
            groups,
            resting,
            first_event_t,
            last_clip_end,
            track,
            hovers: if style.cursor.sync_hovers {
                let mut h = input.hovers.clone();
                h.sort_by(|a, b| a.0.total_cmp(&b.0));
                h
            } else {
                Vec::new()
            },
        };

        let loupe_spring = SpringConfig {
            stiffness: screen_spring.stiffness * 1.5,
            ..screen_spring
        };
        let tilt_spring = match style.cursor.rotation_mode {
            RotationMode::Follow => FOLLOW_SPRING,
            RotationMode::Tilt => TILT_SPRING,
        };

        let mut remembered = Loupe::default();
        let first = planner.targets(0, &remembered);

        let mut screen = RectAnim::new(first.screen, screen_spring);
        let mut background = RectAnim::new(first.background, screen_spring);
        let mut hot_x = AnimatedScalar::new(first.hot.x, first.cursor_spring);
        let mut hot_y = AnimatedScalar::new(first.hot.y, first.cursor_spring);
        let mut scale = AnimatedScalar::new(first.scale, first.press_spring);
        let mut tilt = AnimatedScalar::new(first.tilt, tilt_spring);
        let mut opacity = AnimatedScalar::new(first.opacity, first.fade_spring);
        let mut blur = AnimatedScalar::new(first.blur, FADE_SPRING);
        let mut loupe_x = AnimatedScalar::new(first.loupe.center.x, loupe_spring);
        let mut loupe_y = AnimatedScalar::new(first.loupe.center.y, loupe_spring);
        let mut loupe_amount = AnimatedScalar::new(first.loupe.amount, loupe_spring);
        let mut loupe_radius = AnimatedScalar::new(first.loupe.radius, loupe_spring);
        let mut loupe_mag = AnimatedScalar::new(first.loupe.magnification, loupe_spring);

        let step_ms = 1000.0 / FPS;
        let mut frames = Vec::with_capacity(count);
        for k in 0..count {
            let tg = if k == 0 {
                first
            } else {
                planner.targets(k, &remembered)
            };
            // Each frame moves toward its own targets: set them, then advance to the frame's
            // time (advancing first would leave every animation a frame behind).
            let sc = if tg.instant {
                SpringConfig::INSTANT
            } else {
                screen_spring
            };
            screen.retarget(tg.screen, sc);
            // The backdrop keeps easing even when the screen snaps.
            background.retarget(tg.background, screen_spring);

            if tg.loupe.amount > 0.0 {
                remembered = tg.loupe;
            }
            if loupe_amount.value() < 0.01 && tg.loupe.amount > 0.0 {
                loupe_x = AnimatedScalar::new(tg.loupe.center.x, loupe_spring);
                loupe_y = AnimatedScalar::new(tg.loupe.center.y, loupe_spring);
                loupe_radius = AnimatedScalar::new(tg.loupe.radius, loupe_spring);
                loupe_mag = AnimatedScalar::new(tg.loupe.magnification, loupe_spring);
            }
            loupe_x.set_target(tg.loupe.center.x);
            loupe_y.set_target(tg.loupe.center.y);
            loupe_amount.set_target(tg.loupe.amount);
            loupe_radius.set_target(tg.loupe.radius);
            loupe_mag.set_target(tg.loupe.magnification);

            for (a, v) in [(&mut hot_x, tg.hot.x), (&mut hot_y, tg.hot.y)] {
                a.set_target(v);
                a.set_config(tg.cursor_spring);
            }
            scale.set_target(tg.scale);
            scale.set_config(tg.press_spring);
            tilt.set_target(tg.tilt);
            opacity.set_target(tg.opacity);
            opacity.set_config(tg.fade_spring);
            blur.set_target(tg.blur);
            if k > 0 {
                screen.advance(step_ms);
                background.advance(step_ms);
                for a in [
                    &mut hot_x,
                    &mut hot_y,
                    &mut scale,
                    &mut tilt,
                    &mut opacity,
                    &mut blur,
                    &mut loupe_x,
                    &mut loupe_y,
                    &mut loupe_amount,
                    &mut loupe_radius,
                    &mut loupe_mag,
                ] {
                    a.advance(step_ms);
                }
            }

            frames.push(Frame {
                screen_rect: screen.value(),
                background_rect: background.value(),
                cursor_hotspot: Point::new(hot_x.value(), hot_y.value()),
                cursor_scale: scale.value(),
                cursor_rotation: tilt.value(),
                cursor_opacity: clamp(opacity.value(), 0.0, 1.0),
                cursor_blur: blur.value().max(0.0),
                cursor_id: tg.cursor_id,
                loupe: Loupe {
                    center: Point::new(loupe_x.value(), loupe_y.value()),
                    amount: clamp(loupe_amount.value(), 0.0, 1.0),
                    radius: loupe_radius.value(),
                    magnification: loupe_mag.value().max(1.0),
                },
            });

        }

        Motion {
            frames,
            stage_size: stage.size,
            cursor_downs,
        }
    }

    /// The frame at output time `t`, interpolated between simulated frames.
    pub fn frame_at(&self, t: f64) -> Frame {
        let count = self.frames.len();
        if count == 0 {
            return Frame::empty(self.stage_size);
        }
        let f = (t * FPS).max(0.0);
        let i = (f.trunc() as usize).min(count - 1);
        if i + 1 >= count {
            return self.frames[i];
        }
        Frame::interpolate(&self.frames[i], &self.frames[i + 1], f - i as f64)
    }

    /// The frame one sixtieth of a second earlier (for motion blur).
    pub fn previous_frame_at(&self, t: f64) -> Frame {
        self.frame_at((t - 1.0 / FPS).max(0.0))
    }
}
