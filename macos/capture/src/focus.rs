//! Keyboard focus with the Accessibility API, as the Swift app followed it: the focused
//! element's frame and, in editable text, the caret, 15 times a second. The editor keeps what's
//! being typed in frame while zoomed in. Needs Accessibility permission.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFBoolean, CFRange, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use screenshark_capture::{EventLog, now};
use screenshark_core::Rect;

const TIMEOUT: f32 = 0.05;

/// Follows focus until stopped.
pub struct FocusTracker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Whether this app may read other apps' focus.
pub fn is_available() -> bool {
    // SAFETY: a plain query.
    unsafe { AXIsProcessTrusted() }
}

impl FocusTracker {
    /// Starts following focus; `None` without Accessibility permission.
    pub fn start(events: Arc<EventLog>) -> Option<Self> {
        if !is_available() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("focus".into())
            .spawn(move || run(&events, &flag))
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FocusTracker {
    fn drop(&mut self) {
        self.halt();
    }
}

/// An app we switched accessibility on for, with what to put back.
struct Enabled {
    app: CFRetained<AXUIElement>,
    manual: Option<bool>,
    enhanced: Option<bool>,
}

fn run(events: &EventLog, stop: &AtomicBool) {
    let own = std::process::id() as i32;
    // SAFETY: the system-wide element is always valid.
    let system = unsafe { AXUIElement::new_system_wide() };
    // Don't let a hung app stall the tracker.
    unsafe { system.set_messaging_timeout(TIMEOUT) };
    let mut enabled: HashMap<i32, Enabled> = HashMap::new();
    let mut last: Option<(Option<Rect>, Option<Rect>)> = None;
    while !stop.load(Ordering::Relaxed) {
        // A pool per pass: this thread has none, and the apps' accessibility objects would
        // otherwise pile up for the whole recording.
        objc2::rc::autoreleasepool(|_| {
            enable_for_focused_app(&system, own, &mut enabled);
            let (caret, element) = read_focus(&system, own);
            let host = now();
            if last.as_ref() != Some(&(caret, element)) && events.focus(host, caret, element) {
                last = Some((caret, element));
            }
        });
        std::thread::sleep(Duration::from_millis(66));
    }
    restore(enabled);
}

fn name(s: &'static str) -> CFRetained<CFString> {
    CFString::from_static_str(s)
}

pub(crate) fn copy(element: &AXUIElement, attribute: &'static str) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: AX writes one retained value (or nothing) into `value`.
    let error =
        unsafe { element.copy_attribute_value(&name(attribute), NonNull::from(&mut value)) };
    if error != AXError::Success {
        return None;
    }
    NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) })
}

fn parameterized(
    element: &AXUIElement,
    attribute: &'static str,
    parameter: &CFType,
) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: as in `copy`.
    let error = unsafe {
        element.copy_parameterized_attribute_value(
            &name(attribute),
            parameter,
            NonNull::from(&mut value),
        )
    };
    if error != AXError::Success {
        return None;
    }
    NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) })
}

pub(crate) fn ax_value<T: Copy>(value: &CFType, kind: AXValueType, empty: T) -> Option<T> {
    let value = value.downcast_ref::<AXValue>()?;
    let mut out = empty;
    // SAFETY: `out` has the layout of `kind`'s C type, checked first.
    unsafe {
        (value.r#type() == kind && value.value(kind, NonNull::from(&mut out).cast::<c_void>()))
            .then_some(out)
    }
}

fn rect(r: CGRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

fn plausible(r: CGRect, max_height: f64) -> bool {
    r.origin.x.is_finite()
        && r.origin.y.is_finite()
        && !(r.origin.x == 0.0 && r.origin.y == 0.0)
        && r.size.height <= max_height
        && r.size.width < 20_000.0
}

fn pid(element: &AXUIElement) -> i32 {
    let mut pid = 0;
    // SAFETY: AX writes one pid.
    unsafe { element.pid(NonNull::from(&mut pid)) };
    pid
}

/// The caret and focused element, in global points; nothing for this app's own windows.
fn read_focus(system: &AXUIElement, own: i32) -> (Option<Rect>, Option<Rect>) {
    let Some(element) =
        copy(system, "AXFocusedUIElement").and_then(|e| e.downcast::<AXUIElement>().ok())
    else {
        return (None, None);
    };
    if pid(&element) == own {
        return (None, None);
    }
    // SAFETY: a plain setting on a live element.
    unsafe { element.set_messaging_timeout(TIMEOUT) };
    (caret(&element).map(rect), frame(&element).map(rect))
}

pub(crate) fn frame(element: &AXUIElement) -> Option<CGRect> {
    let p = ax_value(
        &*copy(element, "AXPosition")?,
        AXValueType::CGPoint,
        CGPoint::default(),
    )?;
    let s = ax_value(
        &*copy(element, "AXSize")?,
        AXValueType::CGSize,
        CGSize::default(),
    )?;
    let r = CGRect::new(p, s);
    plausible(r, 10_000.0).then_some(r)
}

/// The caret for native text (a selected range) or web content (text markers).
fn caret(element: &AXUIElement) -> Option<CGRect> {
    if let Some(range) = copy(element, "AXSelectedTextRange").and_then(|v| {
        ax_value(
            &v,
            AXValueType::CFRange,
            CFRange {
                location: 0,
                length: 0,
            },
        )
    }) {
        let end = range.location + range.length;
        if let Some(r) = bounds(
            element,
            CFRange {
                location: end,
                length: 0,
            },
        ) {
            return Some(r);
        }
        // Some apps measure nothing for an empty range; measure the character before.
        if end > 0
            && let Some(r) = bounds(
                element,
                CFRange {
                    location: end - 1,
                    length: 1,
                },
            )
        {
            return Some(CGRect::new(
                CGPoint::new(r.origin.x + r.size.width, r.origin.y),
                CGSize::new(1.0, r.size.height),
            ));
        }
    }
    // WebKit and Chromium expose selections as text markers.
    let markers = copy(element, "AXSelectedTextMarkerRange")?;
    let r = ax_value(
        &*parameterized(element, "AXBoundsForTextMarkerRange", &markers)?,
        AXValueType::CGRect,
        CGRect::default(),
    )?;
    plausible(r, 400.0).then(|| {
        CGRect::new(
            CGPoint::new(r.origin.x + r.size.width, r.origin.y),
            CGSize::new(r.size.width.clamp(1.0, 2.0), r.size.height),
        )
    })
}

fn bounds(element: &AXUIElement, mut range: CFRange) -> Option<CGRect> {
    // SAFETY: `range` is a CFRange, as the type says.
    let parameter =
        unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }?;
    let mut r = ax_value(
        &*parameterized(element, "AXBoundsForRange", &parameter)?,
        AXValueType::CGRect,
        CGRect::default(),
    )?;
    if r.size.height < 1.0 {
        r.size.height = 16.0;
    }
    plausible(r, 400.0).then_some(r)
}

fn flag(element: &AXUIElement, attribute: &'static str) -> Option<bool> {
    copy(element, attribute)?
        .downcast::<CFBoolean>()
        .ok()
        .map(|b| b.as_bool())
}

fn set_flag(element: &AXUIElement, attribute: &'static str, on: bool) {
    // SAFETY: setting a boolean attribute on a live element.
    unsafe { element.set_attribute_value(&name(attribute), CFBoolean::new(on)) };
}

/// Chromium browsers and Electron apps only build their accessibility tree (and so expose a
/// caret) once an assistive app asks for it.
fn enable_for_focused_app(system: &AXUIElement, own: i32, enabled: &mut HashMap<i32, Enabled>) {
    let Some(app) =
        copy(system, "AXFocusedApplication").and_then(|a| a.downcast::<AXUIElement>().ok())
    else {
        return;
    };
    let p = pid(&app);
    if p == own || enabled.contains_key(&p) {
        return;
    }
    // SAFETY: a plain setting on a live element.
    unsafe { app.set_messaging_timeout(TIMEOUT) };
    let manual = flag(&app, "AXManualAccessibility");
    let enhanced = flag(&app, "AXEnhancedUserInterface");
    set_flag(&app, "AXManualAccessibility", true);
    set_flag(&app, "AXEnhancedUserInterface", true);
    enabled.insert(
        p,
        Enabled {
            app,
            manual,
            enhanced,
        },
    );
}

/// Puts back what was changed: enhanced UI mode can slow an app's window animations.
fn restore(enabled: HashMap<i32, Enabled>) {
    for e in enabled.into_values() {
        set_flag(&e.app, "AXManualAccessibility", e.manual.unwrap_or(false));
        set_flag(
            &e.app,
            "AXEnhancedUserInterface",
            e.enhanced.unwrap_or(false),
        );
    }
}
