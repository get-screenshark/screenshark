//! Pointer, click and key events on the recording clock, relative to the captured region.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use screenshark_core::package::recording::{
    ClickEvent, FocusSample, InputEvents, KeyEvent, MouseSample,
};
use screenshark_core::pointer::MouseButton;
use screenshark_core::{Point, Rect};

use crate::clock::RecordingClock;

#[derive(Debug, Default)]
struct Log {
    events: InputEvents,
    /// Top-left of the captured region, in the coordinates positions arrive in.
    origin: Point,
    /// The last pointer position seen, in arrival coordinates.
    last: Option<Point>,
    /// Id of the cursor image currently shown.
    cursor: i32,
}

/// Collects input events while recording. Safe to share between capture threads.
#[derive(Debug)]
pub struct EventLog {
    clock: Arc<RecordingClock>,
    log: Mutex<Log>,
}

impl EventLog {
    /// A log for a region whose top-left corner is at `origin`.
    pub fn new(clock: Arc<RecordingClock>, origin: Point) -> Self {
        Self {
            clock,
            log: Mutex::new(Log {
                origin,
                cursor: -1,
                ..Log::default()
            }),
        }
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves the region (window recordings follow the window).
    pub fn set_origin(&self, origin: Point) {
        self.log().origin = origin;
    }

    /// Sets the cursor image shown from now on; `true` if it changed.
    pub fn set_cursor(&self, id: i32) -> bool {
        let mut log = self.log();
        let changed = log.cursor != id;
        log.cursor = id;
        changed
    }

    fn local(log: &Log, p: Point) -> Point {
        Point::new(p.x - log.origin.x, p.y - log.origin.y)
    }

    /// The pointer moved to `p` at host time `host`.
    pub fn move_to(&self, host: f64, p: Point) {
        let mut log = self.log();
        log.last = Some(p);
        let Some(t) = self.clock.recording_time(host) else {
            return;
        };
        let local = Self::local(&log, p);
        let cursor = log.cursor;
        // Samples come from several threads (the input hook, the cursor poll, the start of
        // recording), so one can arrive after a later one: keep them in time order.
        let at = log.events.mouse.partition_point(|m| m.t <= t);
        log.events.mouse.insert(
            at,
            MouseSample {
                t,
                x: local.x,
                y: local.y,
                cursor,
            },
        );
    }

    /// Repeats the last position (e.g. when the cursor image changes, or at the start).
    pub fn synthetic_move(&self, host: f64) {
        let last = self.log().last;
        if let Some(p) = last {
            self.move_to(host, p);
        }
    }

    /// A button went down at `p` (the last pointer position if `None`).
    pub fn press(&self, host: f64, p: Option<Point>, button: MouseButton) {
        let Some(t) = self.clock.recording_time(host) else {
            return;
        };
        let mut log = self.log();
        let Some(p) = p.or(log.last) else {
            return;
        };
        let local = Self::local(&log, p);
        let cursor = log.cursor;
        log.events.clicks.push(ClickEvent {
            t,
            x: local.x,
            y: local.y,
            button,
            up_t: None,
        });
        log.events.mouse.push(MouseSample {
            t,
            x: local.x,
            y: local.y,
            cursor,
        });
    }

    /// A button came up: closes the last open click.
    pub fn release(&self, host: f64) {
        let Some(t) = self.clock.recording_time(host) else {
            return;
        };
        let mut log = self.log();
        if let Some(click) = log
            .events
            .clicks
            .iter_mut()
            .rev()
            .find(|c| c.up_t.is_none())
        {
            click.up_t = Some(t);
        }
    }

    /// A key was pressed (not auto-repeat).
    pub fn key(&self, host: f64, key_code: i64, label: String, modifiers: u32) {
        self.push_key(host, key_code, label, modifiers, false);
    }

    /// A held key's auto-repeat: kept (it keeps its shortcut on screen) but not counted as
    /// typing.
    pub fn key_repeat(&self, host: f64, key_code: i64, label: String, modifiers: u32) {
        self.push_key(host, key_code, label, modifiers, true);
    }

    fn push_key(&self, host: f64, key_code: i64, label: String, modifiers: u32, repeat: bool) {
        let Some(t) = self.clock.recording_time(host) else {
            return;
        };
        self.log().events.keys.push(KeyEvent {
            t,
            key_code,
            label,
            modifiers,
            repeat,
        });
    }

    /// Where keyboard focus was: the caret and the focused element, in the coordinates
    /// positions arrive in. `false` if it wasn't recorded (not recording yet, or paused).
    pub fn focus(&self, host: f64, caret: Option<Rect>, element: Option<Rect>) -> bool {
        let Some(t) = self.clock.recording_time(host) else {
            return false;
        };
        let mut log = self.log();
        let local = |r: Rect| {
            let p = Self::local(&log, Point::new(r.x, r.y));
            Rect::new(p.x, p.y, r.w, r.h)
        };
        let sample = FocusSample {
            t,
            caret: caret.map(local),
            element: element.map(local),
        };
        log.events.focus.push(sample);
        true
    }

    /// The events so far.
    pub fn snapshot(&self) -> InputEvents {
        self.log().events.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_on_the_recording_clock() {
        let clock = Arc::new(RecordingClock::new());
        let log = EventLog::new(clock.clone(), Point::new(100.0, 50.0));
        // Before the start: remembered but not recorded.
        log.move_to(1.0, Point::new(150.0, 70.0));
        clock.start(2.0);
        log.synthetic_move(2.0);
        log.set_cursor(3);
        log.press(2.5, None, MouseButton::Left);
        log.release(2.6);
        log.key(3.0, 4, "h".into(), 0);
        let e = log.snapshot();
        assert_eq!(e.mouse.len(), 2);
        assert_eq!(
            (e.mouse[0].t, e.mouse[0].x, e.mouse[0].y, e.mouse[0].cursor),
            (0.0, 50.0, 20.0, -1)
        );
        assert_eq!(e.mouse[1].cursor, 3);
        assert_eq!(
            (e.clicks[0].t, e.clicks[0].up_t),
            (0.5, Some(0.6000000000000001))
        );
        assert_eq!(e.keys[0].label, "h");
    }

    #[test]
    fn late_samples_go_in_time_order() {
        let clock = Arc::new(RecordingClock::new());
        let log = EventLog::new(clock.clone(), Point::new(0.0, 0.0));
        clock.start(10.0);
        log.move_to(10.2, Point::new(1.0, 1.0));
        // The start's own sample, logged after a move that came in while it was being made.
        log.move_to(10.0, Point::new(0.0, 0.0));
        log.move_to(10.3, Point::new(2.0, 2.0));
        let t: Vec<f64> = log.snapshot().mouse.iter().map(|m| m.t).collect();
        assert!(t.windows(2).all(|w| w[0] <= w[1]), "{t:?}");
        assert_eq!(t.len(), 3);
    }
}
