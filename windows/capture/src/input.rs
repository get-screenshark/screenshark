//! Clicks and key presses, through low-level hooks (no permission needed on Windows, unlike
//! the Mac's Input Monitoring). Pointer movement comes from the cursor tracker; the hooks
//! give each press its exact position. Events are only kept while the recording clock runs
//! ([`EventLog`] drops the rest). Keys are labelled in the layout of the app typed into
//! ([`crate::keys`]).
//!
//! Windows doesn't send this process input aimed at apps running as administrator; those
//! clicks and keys are missing unless the app runs elevated too.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use screenshark_capture::{EventLog, now};
use screenshark_core::Point;
use screenshark_core::pointer::MouseButton;
use screenshark_core::scene::{MOD_CAPS, MOD_COMMAND, MOD_CONTROL, MOD_OPTION, MOD_SHIFT};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::keys;

/// `KBDLLHOOKSTRUCT.flags`: an extended key (the keypad's Enter, the right-hand modifiers).
const EXTENDED: u32 = 0x01;
/// The scan code Windows gives the left Ctrl it sends ahead of AltGr.
const ALTGR_CTRL: u32 = 0x200;

/// What the hooks share.
struct Hooks {
    events: Arc<EventLog>,
    /// Pixels per point of the recorded region.
    scale: f64,
    modifiers: AtomicU32,
    /// Keys held, to tell auto-repeat from presses.
    down: Mutex<HashSet<u32>>,
    caps_lock: AtomicBool,
    /// AltGr is held (it picks characters, like Shift; it isn't the Alt key).
    altgr: AtomicBool,
    /// Windows just sent the left Ctrl that comes before an AltGr.
    altgr_ctrl: AtomicBool,
}

/// The hooks' state; one recording at a time.
static ACTIVE: Mutex<Option<Arc<Hooks>>> = Mutex::new(None);

fn active() -> Option<Arc<Hooks>> {
    ACTIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Reads clicks and keys until stopped.
pub struct InputMonitor {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl InputMonitor {
    /// Starts the hooks; `None` if Windows refused them. Positions are turned into points by
    /// dividing by `scale`.
    pub fn start(events: Arc<EventLog>, scale: f64) -> Option<Self> {
        // SAFETY: a plain query.
        let caps = unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) } & 1 != 0;
        *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Hooks {
            events,
            scale,
            modifiers: AtomicU32::new(0),
            down: Mutex::new(HashSet::new()),
            caps_lock: AtomicBool::new(caps),
            altgr: AtomicBool::new(false),
            altgr_ctrl: AtomicBool::new(false),
        }));
        let (tx, rx) = std::sync::mpsc::channel::<Option<u32>>();
        let thread = std::thread::Builder::new()
            .name("input-hooks".into())
            .spawn(move || {
                // SAFETY: the hooks are removed before the thread ends; the procedures only
                // read the shared state.
                unsafe {
                    let module = GetModuleHandleW(None).ok();
                    let module = module.map(|m| windows::Win32::Foundation::HINSTANCE(m.0));
                    let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0);
                    let keyboard =
                        SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0);
                    let (Ok(mouse), Ok(keyboard)) = (mouse, keyboard) else {
                        let _ = tx.send(None);
                        return;
                    };
                    let _ = tx.send(Some(GetCurrentThreadId()));
                    // Low-level hooks run on this thread's message loop.
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
                    let _ = UnhookWindowsHookEx(mouse);
                    let _ = UnhookWindowsHookEx(keyboard);
                }
            })
            .ok()?;
        match rx.recv() {
            Ok(Some(thread_id)) => Some(Self {
                thread_id,
                thread: Some(thread),
            }),
            _ => {
                let _ = thread.join();
                *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = None;
                None
            }
        }
    }

    /// Removes the hooks and waits for their thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(t) = self.thread.take() {
            // SAFETY: posts to our own hook thread.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = t.join();
            *ACTIVE.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }
}

impl Drop for InputMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && let Some(hooks) = active()
    {
        // SAFETY: for WH_MOUSE_LL, `lparam` points at an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let host = now();
        let p = Point::new(
            f64::from(info.pt.x) / hooks.scale,
            f64::from(info.pt.y) / hooks.scale,
        );
        let msg = wparam.0 as u32;
        let button = match msg {
            WM_LBUTTONDOWN | WM_LBUTTONUP => Some(MouseButton::Left),
            WM_RBUTTONDOWN | WM_RBUTTONUP => Some(MouseButton::Right),
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                Some(MouseButton::Other)
            }
            _ => None,
        };
        if let Some(button) = button {
            match msg {
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                    hooks.events.press(host, Some(p), button);
                }
                _ => hooks.events.release(host),
            }
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn modifier_bit(vk: u32) -> Option<u32> {
    Some(match vk {
        0xA2 | 0xA3 | 0x11 => MOD_CONTROL,
        0xA4 | 0xA5 | 0x12 => MOD_OPTION,
        0xA0 | 0xA1 | 0x10 => MOD_SHIFT,
        0x5B | 0x5C => MOD_COMMAND,
        _ => return None,
    })
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32
        && let Some(hooks) = active()
    {
        // SAFETY: for WH_KEYBOARD_LL, `lparam` points at a KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let pressed = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let released = matches!(wparam.0 as u32, WM_KEYUP | WM_SYSKEYUP);
        if pressed || released {
            handle(&hooks, info.vkCode, info.scanCode, info.flags.0, pressed);
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn handle(hooks: &Hooks, vk: u32, scan: u32, flags: u32, pressed: bool) {
    let host = now();
    // The left Ctrl Windows sends ahead of AltGr isn't a key the user pressed.
    if vk == 0xA2 && scan & ALTGR_CTRL != 0 {
        hooks.altgr_ctrl.store(pressed, Ordering::Relaxed);
        return;
    }
    if vk == 0xA5 {
        if pressed && hooks.altgr_ctrl.load(Ordering::Relaxed) {
            hooks.altgr.store(true, Ordering::Relaxed);
        }
        if hooks.altgr.load(Ordering::Relaxed) {
            if !pressed {
                hooks.altgr.store(false, Ordering::Relaxed);
            }
            return;
        }
    }
    let repeat = {
        let mut down = hooks.down.lock().unwrap_or_else(PoisonError::into_inner);
        if pressed {
            !down.insert(vk)
        } else {
            !down.remove(&vk)
        }
    };
    if let Some(bit) = modifier_bit(vk) {
        if pressed {
            hooks.modifiers.fetch_or(bit, Ordering::Relaxed);
        } else {
            hooks.modifiers.fetch_and(!bit, Ordering::Relaxed);
        }
        return;
    }
    if !pressed {
        return;
    }
    if vk == u32::from(VK_CAPITAL.0) {
        if !repeat {
            hooks.caps_lock.fetch_xor(true, Ordering::Relaxed);
        }
        return;
    }
    let mods = hooks.modifiers.load(Ordering::Relaxed);
    let (typed, base) = keys::typed_and_base(
        vk as u16,
        scan,
        mods,
        hooks.caps_lock.load(Ordering::Relaxed),
        hooks.altgr.load(Ordering::Relaxed),
        keys::foreground_layout(),
    );
    let text = keys::label(vk as u16, flags & EXTENDED != 0, mods, typed, base);
    // Caps lock shows as a modifier (Screen Studio's ⇪); a held key's repeats keep its
    // shortcut on screen.
    let mods = if hooks.caps_lock.load(Ordering::Relaxed) { mods | MOD_CAPS } else { mods };
    if repeat {
        hooks.events.key_repeat(host, i64::from(vk), text, mods);
    } else {
        hooks.events.key(host, i64::from(vk), text, mods);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screenshark_capture::RecordingClock;

    fn hooks() -> Hooks {
        let clock = Arc::new(RecordingClock::new());
        clock.start(0.0);
        Hooks {
            events: Arc::new(EventLog::new(clock, Point::new(0.0, 0.0))),
            scale: 1.0,
            modifiers: AtomicU32::new(0),
            down: Mutex::new(HashSet::new()),
            caps_lock: AtomicBool::new(false),
            altgr: AtomicBool::new(false),
            altgr_ctrl: AtomicBool::new(false),
        }
    }

    #[test]
    fn presses_once_with_modifiers() {
        let h = hooks();
        handle(&h, 0xA2, 0x1D, 0, true); // left Ctrl
        handle(&h, u32::from(b'C'), 0x2E, 0, true);
        handle(&h, u32::from(b'C'), 0x2E, 0, true); // auto-repeat
        handle(&h, u32::from(b'C'), 0x2E, 0, false);
        handle(&h, 0xA2, 0x1D, 0, false);
        let keys = h.events.snapshot().keys;
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].modifiers, MOD_CONTROL);
        assert_eq!(keys[0].label, "C");
    }

    #[test]
    fn altgr_is_not_ctrl_alt() {
        let h = hooks();
        handle(&h, 0xA2, 0x21D, 0, true); // the Ctrl Windows sends first
        handle(&h, 0xA5, 0x38, EXTENDED, true); // AltGr
        assert_eq!(h.modifiers.load(Ordering::Relaxed), 0);
        assert!(h.altgr.load(Ordering::Relaxed));
        handle(&h, 0xA5, 0x38, EXTENDED, false);
        assert!(!h.altgr.load(Ordering::Relaxed));
    }
}
