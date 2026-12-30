//! Clicks, keys and pointer moves from a listen-only event tap (Input Monitoring permission),
//! on its own thread, as the Swift app recorded them.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use screenshark_capture::{EventLog, now};
use screenshark_core::Point;
use screenshark_core::pointer::MouseButton;
use screenshark_core::scene::{
    MOD_CAPS, MOD_COMMAND, MOD_CONTROL, MOD_FUNCTION, MOD_OPTION, MOD_SHIFT,
};

use crate::keys;

struct Shared {
    events: Arc<EventLog>,
    tap: OnceLock<SendPort>,
}

struct SendPort(CFRetained<CFMachPort>);
// SAFETY: CFMachPort is a thread-safe CoreFoundation object.
unsafe impl Send for SendPort {}
unsafe impl Sync for SendPort {}

struct SendLoop(CFRetained<CFRunLoop>);
// SAFETY: CFRunLoopStop may be called from any thread.
unsafe impl Send for SendLoop {}

/// Records input until stopped.
pub struct InputMonitor {
    shared: Arc<Shared>,
    run_loop: Arc<Mutex<Option<SendLoop>>>,
    thread: Option<JoinHandle<()>>,
}

fn point(event: &CGEvent) -> Point {
    let p = CGEvent::location(Some(event));
    Point::new(p.x, p.y)
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    info: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `info` is the `Shared` kept alive by the monitor until the tap is gone; `event`
    // is valid for the call.
    let (shared, ev) = unsafe { (&*info.cast::<Shared>(), event.as_ref()) };
    let host = now();
    let events = &shared.events;
    match kind {
        // macOS turns a slow tap off; turn it back on.
        CGEventType::TapDisabledByTimeout => {
            if let Some(tap) = shared.tap.get() {
                CGEvent::tap_enable(&tap.0, true);
            }
        }
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => events.move_to(host, point(ev)),
        CGEventType::LeftMouseDown => events.press(host, Some(point(ev)), MouseButton::Left),
        CGEventType::RightMouseDown => events.press(host, Some(point(ev)), MouseButton::Right),
        CGEventType::OtherMouseDown => events.press(host, Some(point(ev)), MouseButton::Other),
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            events.release(host)
        }
        CGEventType::KeyDown => {
            let code = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode);
            let flags = CGEvent::flags(Some(ev));
            let (label, mods) = (label(ev, code, flags), modifiers(flags));
            // A held key's repeats keep its shortcut on screen (as in Screen Studio).
            if CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventAutorepeat) != 0 {
                events.key_repeat(host, code, label, mods);
            } else {
                events.key(host, code, label, mods);
            }
        }
        _ => {}
    }
    event.as_ptr()
}

/// What a key press shows: the typed character, or the key's name.
fn label(event: &CGEvent, code: i64, flags: CGEventFlags) -> String {
    let combo = flags.intersects(CGEventFlags::MaskControl | CGEventFlags::MaskAlternate);
    let mut chars = [0u16; 4];
    let mut length = 0;
    // SAFETY: the buffer holds `chars.len()` units.
    unsafe {
        CGEvent::keyboard_get_unicode_string(
            Some(event),
            chars.len() as _,
            &mut length,
            chars.as_mut_ptr(),
        );
    }
    let typed = String::from_utf16_lossy(&chars[..(length as usize).min(chars.len())]);
    keys::label(code, &typed, combo)
}

fn modifiers(flags: CGEventFlags) -> u32 {
    [
        (CGEventFlags::MaskCommand, MOD_COMMAND),
        (CGEventFlags::MaskAlternate, MOD_OPTION),
        (CGEventFlags::MaskControl, MOD_CONTROL),
        (CGEventFlags::MaskShift, MOD_SHIFT),
        (CGEventFlags::MaskSecondaryFn, MOD_FUNCTION),
        (CGEventFlags::MaskAlphaShift, MOD_CAPS),
    ]
    .into_iter()
    .filter(|(f, _)| flags.contains(*f))
    .fold(0, |m, (_, bit)| m | bit)
}

impl InputMonitor {
    /// Starts listening; `None` without Input Monitoring permission.
    pub fn start(events: Arc<EventLog>) -> Option<Self> {
        let shared = Arc::new(Shared {
            events,
            tap: OnceLock::new(),
        });
        let mask = [
            CGEventType::MouseMoved,
            CGEventType::LeftMouseDragged,
            CGEventType::RightMouseDragged,
            CGEventType::OtherMouseDragged,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::KeyDown,
        ]
        .into_iter()
        .fold(0u64, |m, t| m | (1 << t.0));
        // SAFETY: the callback reads `shared`, which outlives the tap (it's invalidated in
        // `stop` before the last reference goes).
        let tap = unsafe {
            CGEvent::tap_create(
                CGEventTapLocation::SessionEventTap,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                mask,
                Some(callback),
                Arc::as_ptr(&shared).cast_mut().cast(),
            )
        }?;
        let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0)?;
        let _ = shared.tap.set(SendPort(tap));
        let run_loop = Arc::new(Mutex::new(None));
        let slot = run_loop.clone();
        let tap_shared = shared.clone();
        let source = SendSource(source);
        let thread = std::thread::Builder::new()
            .name("input".into())
            .spawn(move || {
                let source = source;
                let Some(current) = CFRunLoop::current() else {
                    return;
                };
                // SAFETY: CoreFoundation's own mode constant.
                current.add_source(Some(&source.0), unsafe { kCFRunLoopCommonModes });
                if let Some(tap) = tap_shared.tap.get() {
                    CGEvent::tap_enable(&tap.0, true);
                }
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(SendLoop(current));
                CFRunLoop::run();
            })
            .ok()?;
        Some(Self {
            shared,
            run_loop,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        if let Some(tap) = self.shared.tap.get() {
            CGEvent::tap_enable(&tap.0, false);
            tap.0.invalidate();
        }
        // The thread may not have reached its run loop yet; wait for it.
        loop {
            if let Some(l) = self
                .run_loop
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
            {
                l.0.stop();
                break;
            }
            if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.halt();
        }
    }
}

struct SendSource(CFRetained<objc2_core_foundation::CFRunLoopSource>);
// SAFETY: handed to the thread that adds it to its run loop, and only used there.
unsafe impl Send for SendSource {}
