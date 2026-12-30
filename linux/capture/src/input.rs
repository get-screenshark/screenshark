//! Clicks and key presses, read from the input devices. Wayland shows apps no input outside
//! their own windows, so this needs read access to `/dev/input` (the `input` group); without
//! it, recordings have pointer movement (from the screen cast) but no clicks or keys.
//!
//! Events are only kept while the recording clock runs ([`EventLog`] drops the rest). Keys are
//! labelled in the user's own keyboard layout ([`Keyboard`]).

use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use evdev::{Device, EventSummary, KeyCode};
use screenshark_capture::{EventLog, now};
use screenshark_core::pointer::MouseButton;
use screenshark_core::scene::{MOD_COMMAND, MOD_CONTROL, MOD_OPTION, MOD_SHIFT};

use crate::keyboard::{Keyboard, Setup};

/// How often idle devices are checked (they are read without blocking so they can stop).
const POLL: Duration = Duration::from_millis(5);
/// How often the desktop's keyboard layout is checked (the user may switch while recording).
const LAYOUT_POLL: Duration = Duration::from_secs(1);

/// What all the readers share: the modifiers held and the keyboard layout's state.
struct Shared {
    modifiers: AtomicU32,
    /// `None` if libxkbcommon isn't there (keys are then labelled as on a US keyboard).
    keyboard: Mutex<Option<Keyboard>>,
}

/// Reads every keyboard and mouse until stopped.
pub struct InputMonitor {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl InputMonitor {
    /// Starts reading; `None` if no keyboard or mouse could be opened (no permission).
    pub fn start(events: Arc<EventLog>) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            modifiers: AtomicU32::new(0),
            keyboard: Mutex::new(Keyboard::from_desktop()),
        });
        let mut threads = Vec::new();
        for (_, device) in evdev::enumerate() {
            let keys = device.supported_keys();
            let useful =
                keys.is_some_and(|k| k.contains(KeyCode::KEY_A) || k.contains(KeyCode::BTN_LEFT));
            if !useful || device.set_nonblocking(true).is_err() {
                continue;
            }
            let (stop, shared, events) = (stop.clone(), shared.clone(), events.clone());
            let name = format!("input-{}", device.name().unwrap_or("device"));
            if let Ok(t) = std::thread::Builder::new()
                .name(name)
                .spawn(move || read(device, &stop, &shared, &events))
            {
                threads.push(t);
            }
        }
        if threads.is_empty() {
            return None;
        }
        let (stop2, shared2) = (stop.clone(), shared.clone());
        if let Ok(t) = std::thread::Builder::new()
            .name("keyboard-layout".into())
            .spawn(move || follow_layout(&stop2, &shared2))
        {
            threads.push(t);
        }
        Some(Self { stop, threads })
    }

    /// Stops reading and waits for the reader threads.
    pub fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
    }
}

/// Keeps the keyboard on the layout the desktop uses, recompiling it if the layouts change.
fn follow_layout(stop: &AtomicBool, shared: &Shared) {
    let mut waited = Duration::ZERO;
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(POLL * 20);
        waited += POLL * 20;
        if waited < LAYOUT_POLL {
            continue;
        }
        waited = Duration::ZERO;
        let Some(setup) = Setup::from_desktop() else {
            continue;
        };
        let mut keyboard = shared.keyboard.lock().unwrap_or_else(PoisonError::into_inner);
        match keyboard.as_mut() {
            Some(k) if k.setup().layouts == setup.layouts && k.setup().options == setup.options => {
                if k.setup().current != setup.current {
                    k.select(setup.current);
                }
            }
            _ => *keyboard = Keyboard::new(setup),
        }
    }
}

fn read(mut device: Device, stop: &AtomicBool, shared: &Shared, events: &EventLog) {
    while !stop.load(Ordering::Relaxed) {
        match device.fetch_events() {
            Ok(batch) => {
                for event in batch {
                    if let EventSummary::Key(_, code, value) = event.destructure() {
                        handle(code, value, shared, events);
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(POLL),
            // The device went away.
            Err(_) => return,
        }
    }
}

fn modifier_bit(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::KEY_LEFTCTRL | KeyCode::KEY_RIGHTCTRL => MOD_CONTROL,
        KeyCode::KEY_LEFTALT | KeyCode::KEY_RIGHTALT => MOD_OPTION,
        KeyCode::KEY_LEFTSHIFT | KeyCode::KEY_RIGHTSHIFT => MOD_SHIFT,
        KeyCode::KEY_LEFTMETA | KeyCode::KEY_RIGHTMETA => MOD_COMMAND,
        _ => return None,
    })
}

fn button(code: KeyCode) -> Option<MouseButton> {
    Some(match code {
        KeyCode::BTN_LEFT => MouseButton::Left,
        KeyCode::BTN_RIGHT => MouseButton::Right,
        KeyCode::BTN_MIDDLE | KeyCode::BTN_SIDE | KeyCode::BTN_EXTRA => MouseButton::Other,
        _ => return None,
    })
}

/// `value`: 1 press, 0 release, 2 auto-repeat.
fn handle(code: KeyCode, value: i32, shared: &Shared, events: &EventLog) {
    let host = now();
    let modifiers = &shared.modifiers;
    if let Some(button) = button(code) {
        match value {
            1 => events.press(host, None, button),
            0 => events.release(host),
            _ => {}
        }
        return;
    }
    // Touchpads report fingers touching as buttons (BTN_TOUCH, BTN_TOOL_FINGER, …): not keys.
    // Taps that click are made by the desktop from these, and never reach the device.
    if (KeyCode::BTN_TOOL_PEN.code()..KeyCode::BTN_GEAR_DOWN.code()).contains(&code.code()) {
        return;
    }
    let mut keyboard = shared.keyboard.lock().unwrap_or_else(PoisonError::into_inner);
    // What the key types is read before its press reaches the layout's state (a repeat's is
    // the same as its press's).
    let typed = (value != 0)
        .then(|| keyboard.as_ref().map(|k| (k.typed(code.code()), k.base(code.code()))))
        .flatten();
    let altgr = keyboard.as_ref().is_some_and(|k| k.is_altgr(code.code()));
    if value != 2
        && let Some(k) = keyboard.as_mut()
    {
        k.update(code.code(), value == 1);
    }
    drop(keyboard);
    // AltGr picks characters (like Shift); it isn't the Option key.
    if let Some(bit) = modifier_bit(code).filter(|_| !altgr) {
        match value {
            1 => modifiers.fetch_or(bit, Ordering::Relaxed),
            0 => modifiers.fetch_and(!bit, Ordering::Relaxed),
            _ => 0,
        };
        return;
    }
    if altgr {
        return;
    }
    if value != 0 {
        let mods = modifiers.load(Ordering::Relaxed);
        let text = match typed {
            Some((typed, base)) => label_in_layout(code, mods, typed, base),
            None => label(code, mods),
        };
        // A held key's repeats keep its shortcut on screen (as in Screen Studio).
        if value == 2 {
            events.key_repeat(host, i64::from(code.code()), text, mods);
        } else {
            events.key(host, i64::from(code.code()), text, mods);
        }
    }
}

/// [`label`] with the characters from the user's layout: `typed` (what the key typed) and
/// `base` (the key's character with no modifiers).
fn label_in_layout(
    code: KeyCode,
    modifiers: u32,
    typed: Option<String>,
    base: Option<String>,
) -> String {
    if let Some(s) = special(code) {
        return s;
    }
    let combo = modifiers & (MOD_CONTROL | MOD_OPTION) != 0;
    let text = if combo { base.or(typed) } else { typed.or(base) };
    match text {
        Some(t) => t.to_uppercase(),
        None => label(code, modifiers),
    }
}

/// Keys with a symbol instead of a character, as the Mac app labels them.
fn special(code: KeyCode) -> Option<String> {
    let s = match code {
        KeyCode::KEY_ENTER => "⏎",
        KeyCode::KEY_KPENTER => "⌤",
        KeyCode::KEY_TAB => "⇥",
        KeyCode::KEY_SPACE => "Space",
        KeyCode::KEY_BACKSPACE => "⌫",
        KeyCode::KEY_DELETE => "⌦",
        KeyCode::KEY_ESC => "⎋",
        KeyCode::KEY_LEFT => "←",
        KeyCode::KEY_RIGHT => "→",
        KeyCode::KEY_DOWN => "↓",
        KeyCode::KEY_UP => "↑",
        KeyCode::KEY_HOME => "↖",
        KeyCode::KEY_END => "↘",
        KeyCode::KEY_PAGEUP => "⇞",
        KeyCode::KEY_PAGEDOWN => "⇟",
        _ => {
            let c = code.code();
            // F1–F10 are 59–68; F11 and F12 are 87 and 88.
            return match c {
                59..=68 => Some(format!("F{}", c - 58)),
                87 | 88 => Some(format!("F{}", c - 76)),
                _ => None,
            };
        }
    };
    Some(s.to_string())
}

/// What a key types on a US layout: `(plain, with shift)`. Used when libxkbcommon isn't there.
fn us_layout(code: KeyCode) -> Option<(char, char)> {
    const ROWS: [(u16, &str, &str); 4] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
    ];
    let c = code.code();
    ROWS.iter().find_map(|&(start, plain, shifted)| {
        let i = usize::from(c.checked_sub(start)?);
        Some((plain.chars().nth(i)?, shifted.chars().nth(i)?))
    })
}

/// The label of a key press, as the Mac app makes it: a symbol for special keys; for combos
/// with Control or Option (Alt), the key's base character; otherwise the typed character;
/// letters upper-case. This one follows a US layout ([`label_in_layout`] the user's).
fn label(code: KeyCode, modifiers: u32) -> String {
    if let Some(s) = special(code) {
        return s;
    }
    let Some((plain, shifted)) = us_layout(code) else {
        return format!("Key {}", code.code());
    };
    let combo = modifiers & (MOD_CONTROL | MOD_OPTION) != 0;
    let c = if !combo && modifiers & MOD_SHIFT != 0 {
        shifted
    } else {
        plain
    };
    c.to_uppercase().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_like_the_mac() {
        assert_eq!(label(KeyCode::KEY_H, 0), "H");
        assert_eq!(label(KeyCode::KEY_1, MOD_SHIFT), "!");
        // Combos show the base key.
        assert_eq!(label(KeyCode::KEY_1, MOD_CONTROL | MOD_SHIFT), "1");
        assert_eq!(label(KeyCode::KEY_C, MOD_CONTROL), "C");
        assert_eq!(label(KeyCode::KEY_SLASH, 0), "/");
        assert_eq!(label(KeyCode::KEY_BACKSLASH, MOD_SHIFT), "|");
        assert_eq!(label(KeyCode::KEY_ENTER, 0), "⏎");
        assert_eq!(label(KeyCode::KEY_SPACE, MOD_SHIFT), "Space");
        assert_eq!(label(KeyCode::KEY_F1, 0), "F1");
        assert_eq!(label(KeyCode::KEY_F12, 0), "F12");
    }

    #[test]
    fn labels_in_the_users_layout() {
        let s = |v: &str| Some(v.to_string());
        // A German Y key: types z, Ctrl+Z shows Z.
        assert_eq!(label_in_layout(KeyCode::KEY_Y, 0, s("z"), s("z")), "Z");
        // Shift+2 typed a quote; with Control the base character shows.
        assert_eq!(label_in_layout(KeyCode::KEY_2, MOD_SHIFT, s("\""), s("2")), "\"");
        assert_eq!(label_in_layout(KeyCode::KEY_2, MOD_CONTROL | MOD_SHIFT, s("\""), s("2")), "2");
        assert_eq!(label_in_layout(KeyCode::KEY_C, 0, s("с"), s("с")), "С");
        assert_eq!(label_in_layout(KeyCode::KEY_ENTER, 0, None, None), "⏎");
        // Nothing from the layout: the US labels.
        assert_eq!(label_in_layout(KeyCode::KEY_H, 0, None, None), "H");
    }

    #[test]
    fn modifiers_and_buttons() {
        assert_eq!(modifier_bit(KeyCode::KEY_RIGHTCTRL), Some(MOD_CONTROL));
        assert_eq!(modifier_bit(KeyCode::KEY_LEFTMETA), Some(MOD_COMMAND));
        assert_eq!(button(KeyCode::BTN_LEFT), Some(MouseButton::Left));
        assert_eq!(button(KeyCode::KEY_A), None);
    }
}
