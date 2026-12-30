//! Raw pointer input, prepared pointer events, queries and zoom groups.

use serde::{Deserialize, Serialize};

use crate::geometry::{Point, Size};

/// A recorded mouse position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    /// Cursor image index, `-1` = unknown.
    pub cursor: i32,
}

/// Which mouse button was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MouseButton {
    Left,
    Right,
    Other,
}

/// A recorded mouse click.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Click {
    /// Press time.
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    /// Release time, if recorded.
    pub up_t: Option<f64>,
}

impl Click {
    fn release(&self) -> f64 {
        self.up_t.unwrap_or(self.t)
    }
}

/// Everything recorded about the pointer and keyboard during capture.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawInput {
    pub mouse: Vec<MouseSample>,
    pub clicks: Vec<Click>,
    /// Key press times.
    pub keys: Vec<f64>,
    /// When something lit up under the moving mouse (a hover highlight), and where (capture
    /// points), from the screen video.
    pub hovers: Vec<(f64, Point)>,
}

/// Kind of a prepared pointer event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Move,
    Drag,
    Down,
    Up,
}

impl EventKind {
    /// `down` and `up` are click events.
    pub fn is_click(self) -> bool {
        matches!(self, EventKind::Down | EventKind::Up)
    }
}

/// A prepared pointer event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerEvent {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub kind: EventKind,
    pub cursor: i32,
}

impl PointerEvent {
    /// Position of the event.
    pub fn position(&self) -> Point {
        Point::new(self.x, self.y)
    }
}

/// Default display refresh rate used for thinning.
pub const DEFAULT_REFRESH_RATE: f64 = 60.0;
/// Default shake-removal threshold.
pub const DEFAULT_SHAKE_THRESHOLD: f64 = 500.0;

/// Number of leading entries `<= t` in a sorted list.
pub fn upper(list: &[f64], t: f64) -> usize {
    list.partition_point(|&v| v <= t)
}

fn stable_sort_by_t<T>(items: &mut [T], t: impl Fn(&T) -> f64) {
    items.sort_by(|a, b| t(a).partial_cmp(&t(b)).unwrap_or(std::cmp::Ordering::Equal));
}

/// Moves after a release that wait this long show the arrow again.
const SHAPE_RESET_AFTER_UP: f64 = 0.25;

/// Keeps the cursor's shape from changing on hover alone: the shape changes at a press (from
/// the start of the run of that shape before it), when a drag shows another shape, and at a
/// release. Until the first of those, and for a move with another shape more than 250 ms
/// after a release, the arrow shows, taken to be the most common recorded shape. Takes events
/// with their cursor ids filled in.
pub fn optimize_cursor_changes(events: &mut [PointerEvent]) {
    let raw: Vec<i32> = events.iter().map(|e| e.cursor).collect();
    let mut counts = std::collections::BTreeMap::<i32, usize>::new();
    for &c in raw.iter().filter(|&&c| c >= 0) {
        *counts.entry(c).or_default() += 1;
    }
    let Some(arrow) = counts
        .iter()
        .max_by_key(|&(&id, &n)| (n, std::cmp::Reverse(id)))
        .map(|(&id, _)| id)
    else {
        return;
    };
    // Before anything changes it, the arrow shows (not whatever the pointer was over).
    let mut shown = arrow;
    let mut last_up: Option<f64> = None;
    for i in 0..events.len() {
        let actual = raw[i];
        match events[i].kind {
            EventKind::Move => {
                let t = events[i].t;
                if actual != shown && last_up.is_some_and(|u| t - u > SHAPE_RESET_AFTER_UP) {
                    shown = arrow;
                }
            }
            EventKind::Down => {
                if actual != shown {
                    let mut j = i;
                    while j > 0 && raw[j - 1] == actual && !events[j - 1].kind.is_click() {
                        j -= 1;
                        events[j].cursor = actual;
                    }
                    shown = actual;
                }
            }
            EventKind::Drag => shown = actual,
            EventKind::Up => {
                shown = actual;
                last_up = Some(events[i].t);
            }
        }
        events[i].cursor = shown;
    }
}

/// Drops mouse samples that arrive too fast or barely move.
pub fn thin_moves(samples: &[MouseSample], min_interval: f64) -> Vec<MouseSample> {
    let Some(&first) = samples.first() else {
        return Vec::new();
    };
    let n = samples.len();
    let mut out = vec![first];
    let mut last = first;
    for i in 1..n {
        let m = samples[i];
        if m.cursor != last.cursor {
            out.push(m);
            last = m;
            continue;
        }
        if i != n - 1 && samples[i + 1].t - last.t < min_interval {
            continue;
        }
        if (m.x - last.x).hypot(m.y - last.y) < 1.0 {
            continue;
        }
        out.push(m);
        last = m;
    }
    out
}

/// Removes events that jump far away and straight back.
pub fn remove_shake(events: &[PointerEvent], threshold: f64) -> Vec<PointerEvent> {
    if threshold <= 0.0 {
        return events.to_vec();
    }
    let far = |i: usize, j: usize| {
        events
            .get(j)
            .is_some_and(|e| (e.x - events[i].x).abs() + (e.y - events[i].y).abs() > threshold)
    };
    let mut out = Vec::with_capacity(events.len());
    let mut skip_release = false;
    for (i, e) in events.iter().enumerate() {
        if skip_release && e.kind == EventKind::Up {
            skip_release = false;
            continue;
        }
        if far(i, i + 1) && far(i, i + 2) {
            if e.kind == EventKind::Down {
                skip_release = true;
            }
            continue;
        }
        out.push(*e);
    }
    out
}

/// Keeps click events and events at least `min_distance` from the last kept one.
pub fn thin_events(events: &[PointerEvent], min_distance: f64) -> Vec<PointerEvent> {
    let Some(&first) = events.first() else {
        return Vec::new();
    };
    let mut out = vec![first];
    let mut last = first;
    for e in &events[1..] {
        if e.kind.is_click() || (e.x - last.x).hypot(e.y - last.y) >= min_distance {
            out.push(*e);
            last = *e;
        }
    }
    out
}

/// A cluster of pointer activity a cursor-following zoom pans to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomGroup {
    /// Time of the group's first event.
    pub start: f64,
    /// Normalized centre (0…1 of the capture size).
    pub center: Point,
}

/// Prepared pointer events plus the lookup tables used by queries.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PointerEvents {
    pub events: Vec<PointerEvent>,
    pub zoom_events: Vec<PointerEvent>,
    pub times: Vec<f64>,
    pub click_times: Vec<f64>,
    pub key_downs: Vec<f64>,
}

impl PointerEvents {
    /// Prepares events with the default refresh rate and shake threshold.
    pub fn prepare_default(input: &RawInput) -> Self {
        Self::prepare(input, DEFAULT_REFRESH_RATE, DEFAULT_SHAKE_THRESHOLD, false)
    }

    /// Turns raw input into prepared events; `optimize_cursor_changes` keeps the cursor's shape
    /// from changing on hover alone (see [`optimize_cursor_changes`]).
    pub fn prepare(
        input: &RawInput,
        refresh_rate: f64,
        shake_threshold: f64,
        optimize_cursor_changes: bool,
    ) -> Self {
        let mut left: Vec<Click> = input
            .clicks
            .iter()
            .filter(|c| c.button == MouseButton::Left)
            .copied()
            .collect();
        stable_sort_by_t(&mut left, |c| c.t);

        let mut sorted = input.mouse.clone();
        stable_sort_by_t(&mut sorted, |m| m.t);

        let min_interval = (1000.0 / refresh_rate).floor() / 1000.0;
        let thinned = thin_moves(&sorted, min_interval);

        let mut events = Vec::with_capacity(thinned.len() + 2 * left.len());
        let mut j = 0usize;
        for m in &thinned {
            while j < left.len() && left[j].release() < m.t {
                j += 1;
            }
            let pressed = j < left.len() && left[j].t < m.t && m.t < left[j].release();
            events.push(PointerEvent {
                t: m.t,
                x: m.x,
                y: m.y,
                kind: if pressed {
                    EventKind::Drag
                } else {
                    EventKind::Move
                },
                cursor: m.cursor,
            });
        }
        for c in &left {
            events.push(PointerEvent {
                t: c.t,
                x: c.x,
                y: c.y,
                kind: EventKind::Down,
                cursor: -1,
            });
            if let Some(up_t) = c.up_t {
                let n = sorted.partition_point(|m| m.t <= up_t);
                let (x, y) = if n > 0 {
                    (sorted[n - 1].x, sorted[n - 1].y)
                } else {
                    (c.x, c.y)
                };
                events.push(PointerEvent {
                    t: up_t,
                    x,
                    y,
                    kind: EventKind::Up,
                    cursor: -1,
                });
            }
        }
        stable_sort_by_t(&mut events, |e| e.t);

        let mut current = -1;
        for e in &mut events {
            if e.cursor >= 0 {
                current = e.cursor;
            } else {
                e.cursor = current;
            }
        }

        if optimize_cursor_changes {
            self::optimize_cursor_changes(&mut events);
        }
        let events = remove_shake(&events, shake_threshold);
        let mut key_downs = input.keys.clone();
        stable_sort_by_t(&mut key_downs, |&k| k);
        Self::from_events(events, key_downs)
    }

    /// Wraps prepared events with their lookup tables.
    fn from_events(events: Vec<PointerEvent>, key_downs: Vec<f64>) -> Self {
        let zoom_events = thin_events(&events, 10.0);
        let times = events.iter().map(|e| e.t).collect();
        let click_times = events
            .iter()
            .filter(|e| e.kind.is_click())
            .map(|e| e.t)
            .collect();

        Self {
            events,
            zoom_events,
            times,
            click_times,
            key_downs,
        }
    }

    /// The events as a looping video sees them: those in `[start, cut]`, then a copy of the
    /// first of them 1 ms after the last, so the cursor heads back to where it began and no
    /// click happens over the loop's tail.
    pub fn looped(&self, start: f64, cut: f64) -> Self {
        let mut events: Vec<PointerEvent> = self
            .events
            .iter()
            .filter(|e| start <= e.t && e.t <= cut)
            .copied()
            .collect();
        if let (Some(&first), Some(last)) = (events.first(), events.last()) {
            events.push(PointerEvent {
                t: last.t + 0.001,
                kind: EventKind::Move,
                ..first
            });
        }
        Self::from_events(events, self.key_downs.clone())
    }

    /// Index of the last event at or before `t`.
    pub fn last_index(&self, t: f64) -> Option<usize> {
        upper(&self.times, t).checked_sub(1)
    }

    /// Whether a click event happens in `[a, b]` (with a tiny tolerance before `a`).
    pub fn has_click(&self, a: f64, b: f64) -> bool {
        let i = upper(&self.click_times, a - 1e-9);
        i < self.click_times.len() && self.click_times[i] <= b
    }

    /// The event the cursor is at or heading for at time `t`.
    pub fn effective(&self, t: f64, look_ahead: bool) -> Option<&PointerEvent> {
        if look_ahead {
            let mut i = upper(&self.times, t);
            while i > 0 && self.times[i - 1] == t {
                i -= 1;
            }
            while i < self.events.len() && self.events[i].t - t <= 0.5 {
                if self.events[i].kind.is_click() {
                    return Some(&self.events[i]);
                }
                i += 1;
            }
        }
        match self.last_index(t) {
            Some(i) => self.events.get(i),
            None => self.events.first(),
        }
    }

    /// Whether the user is typing at `t` and the pointer has not moved since the last key.
    pub fn is_typing(&self, t: f64) -> bool {
        let end = upper(&self.key_downs, t);
        let start = upper(&self.key_downs, t - 1.8 - 1e-9);
        if end < start + 3 {
            return false;
        }
        let last_key = self.key_downs[end - 1];
        match self.last_index(t) {
            None => true,
            Some(i) => self.events[i].t <= last_key,
        }
    }

    /// Groups of activity for a zoom over `[start, end]` at `scale`; `smoothing` is whether the
    /// cursor is animated.
    pub fn zoom_groups(
        &self,
        start: f64,
        end: f64,
        scale: f64,
        capture: Size,
        stage: Size,
        smoothing: bool,
    ) -> Vec<ZoomGroup> {
        // What the pointer does during the zoom, starting from where it was when the zoom
        // began: that position counts from the start, so a pointer still on its way in pulls
        // the first group toward where it came from.
        let mut candidates: Vec<PointerEvent> = Vec::new();
        let before = self.zoom_events.partition_point(|e| e.t <= start);
        if let Some(&at_start) = before.checked_sub(1).and_then(|i| self.zoom_events.get(i)) {
            candidates.push(PointerEvent { t: start, ..at_start });
        }
        candidates.extend(
            self.zoom_events
                .iter()
                .filter(|e| start < e.t && e.t <= end)
                .copied(),
        );
        if candidates.is_empty() {
            let fallback = if smoothing {
                let i = self.events.partition_point(|e| e.t < start);
                self.events.get(i).filter(|e| e.t - start <= 0.5)
            } else {
                self.effective(start, false)
            };
            match fallback {
                Some(e) => candidates.push(*e),
                None => return Vec::new(),
            }
        }
        // Half of what the stage shows of the recording at this zoom: the recording's size
        // in points, at most the stage's size (1080 high) over the zoom.
        let z = scale.max(0.01);
        let max_w = 0.5 * capture.w.min(stage.w / z);
        let max_h = 0.5 * capture.h.min(stage.h / z);

        let mut groups: Vec<Vec<PointerEvent>> = vec![Vec::new()];
        // Bounding box as (min_x, min_y, max_x, max_y).
        let mut bbox: Option<(f64, f64, f64, f64)> = None;
        for e in candidates {
            let u = match bbox {
                None => (e.x, e.y, e.x, e.y),
                Some((x0, y0, x1, y1)) => (x0.min(e.x), y0.min(e.y), x1.max(e.x), y1.max(e.y)),
            };
            let current = groups.last_mut().expect("at least one group");
            if current.is_empty() || (u.2 - u.0 <= max_w && u.3 - u.1 <= max_h) {
                current.push(e);
                bbox = Some(u);
            } else {
                groups.push(vec![e]);
                bbox = Some((e.x, e.y, e.x, e.y));
            }
        }

        let cw = capture.w.max(1.0);
        let ch = capture.h.max(1.0);
        let mut out = Vec::with_capacity(groups.len());
        for (gi, group) in groups.iter().enumerate() {
            let finish = groups.get(gi + 1).map(|g| g[0].t);
            let mut total = 0.0;
            let mut sx = 0.0;
            let mut sy = 0.0;
            for (ei, e) in group.iter().enumerate() {
                let next = match group.get(ei + 1) {
                    Some(n) => n.t,
                    None => finish.unwrap_or(e.t + 0.1),
                };
                let w = (next - e.t).max(0.0);
                total += w;
                sx += e.x * w;
                sy += e.y * w;
            }
            let (cx, cy) = if total > 0.0 {
                (sx / total, sy / total)
            } else {
                let n = group.len() as f64;
                (
                    group.iter().map(|e| e.x).sum::<f64>() / n,
                    group.iter().map(|e| e.y).sum::<f64>() / n,
                )
            };
            out.push(ZoomGroup {
                start: group[0].t,
                center: Point::new(cx / cw, cy / ch),
            });
        }
        out
    }

    /// Groups over all time at scale 1; they decide where the unzoomed screen rests.
    pub fn resting_groups(&self, capture: Size, stage: Size) -> Vec<ZoomGroup> {
        self.zoom_groups(f64::NEG_INFINITY, f64::INFINITY, 1.0, capture, stage, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t: f64, kind: EventKind, cursor: i32) -> PointerEvent {
        PointerEvent {
            t,
            x: t * 100.0,
            y: 0.0,
            kind,
            cursor,
        }
    }

    #[test]
    fn hover_only_shape_changes_are_dropped() {
        use EventKind::*;
        // 0 = arrow (most common), 1 = hand while over a link.
        let mut events = vec![
            ev(0.0, Move, 0),
            ev(0.1, Move, 0),
            ev(0.2, Move, 1),
            ev(0.3, Move, 0),
            ev(0.4, Move, 0),
            ev(0.5, Move, 1),
            ev(0.6, Move, 1),
            ev(0.7, Down, 1),
            ev(0.8, Up, 1),
            ev(0.9, Move, 1),
            ev(1.2, Move, 1),
            ev(1.3, Move, 0),
            ev(1.4, Move, 0),
            ev(1.5, Move, 0),
            ev(1.6, Move, 0),
        ];
        optimize_cursor_changes(&mut events);
        let shown: Vec<i32> = events.iter().map(|e| e.cursor).collect();
        // The lone hover at 0.2 stays an arrow; the press shows the hand from the start of its
        // run (0.5); 250 ms after the release the arrow is back.
        assert_eq!(shown, [0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn the_arrow_shows_until_something_changes_the_shape() {
        use EventKind::*;
        // 0 = arrow (most common), 1 = text beam: recording starts over a text field.
        let mut events = vec![
            ev(0.0, Move, 1),
            ev(0.1, Move, 1),
            ev(0.2, Move, 0),
            ev(0.3, Move, 0),
            ev(0.4, Move, 0),
            ev(0.45, Move, 0),
            ev(0.5, Move, 1),
            ev(0.6, Down, 1),
        ];
        optimize_cursor_changes(&mut events);
        let shown: Vec<i32> = events.iter().map(|e| e.cursor).collect();
        // The beam only shows from the start of the run the press is in.
        assert_eq!(shown, [0, 0, 0, 0, 0, 0, 1, 1]);
    }

    #[test]
    fn a_zoom_counts_where_the_pointer_was_when_it_began() {
        use EventKind::*;
        let at = |t: f64, x: f64| PointerEvent {
            t,
            x,
            y: 0.0,
            kind: Move,
            cursor: 0,
        };
        // Resting at x = 900 until 2 s, then at 300 from 2.5 s; the zoom starts at 1.5 s.
        let events = PointerEvents::from_events(vec![at(0.0, 900.0), at(2.5, 300.0)], Vec::new());
        let capture = Size::new(1440.0, 900.0);
        let stage = Size::new(1620.0, 1080.0);
        let groups = events.zoom_groups(1.5, 6.0, 1.0, capture, stage, true);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].start, 1.5);
        // 1 s at 900, then 0.1 s at 300 (the last event's own share).
        let expected = (900.0 * 1.0 + 300.0 * 0.1) / 1.1 / 1440.0;
        assert!((groups[0].center.x - expected).abs() < 1e-9);
    }

    #[test]
    fn looped_events_end_back_at_the_first() {
        let events = PointerEvents::from_events(
            vec![
                ev(0.0, EventKind::Move, 0),
                ev(1.0, EventKind::Move, 1),
                ev(2.0, EventKind::Down, 1),
                ev(3.0, EventKind::Move, 1),
            ],
            Vec::new(),
        );
        let looped = events.looped(0.5, 2.5);
        let ts: Vec<f64> = looped.events.iter().map(|e| e.t).collect();
        assert_eq!(ts.len(), 3);
        assert!((ts[2] - 2.001).abs() < 1e-9);
        let last = looped.events[2];
        assert_eq!((last.x, last.cursor, last.kind), (100.0, 1, EventKind::Move));
        assert!(!looped.has_click(2.5, 10.0));
    }
}
