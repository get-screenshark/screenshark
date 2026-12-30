//! Key press labels, as the Mac app makes them: a symbol for special keys; for combos with
//! Ctrl or Alt, the key's base character; otherwise the typed character; letters upper-case.
//! Characters come from the keyboard layout of the app being typed into.

use screenshark_core::scene::{MOD_CONTROL, MOD_OPTION, MOD_SHIFT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, MAPVK_VK_TO_CHAR, MapVirtualKeyExW, ToUnicodeEx, VK_BACK, VK_CAPITAL,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_LEFT, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// Keys with a symbol instead of a character, as the Mac app labels them. `extended` tells
/// the numeric keypad's Enter from the main one.
pub fn special(vk: u16, extended: bool) -> Option<String> {
    let s = match vk {
        v if v == VK_RETURN.0 => {
            if extended {
                "⌤"
            } else {
                "⏎"
            }
        }
        v if v == VK_TAB.0 => "⇥",
        v if v == VK_SPACE.0 => "Space",
        v if v == VK_BACK.0 => "⌫",
        v if v == VK_DELETE.0 => "⌦",
        v if v == VK_ESCAPE.0 => "⎋",
        v if v == VK_LEFT.0 => "←",
        v if v == VK_RIGHT.0 => "→",
        v if v == VK_DOWN.0 => "↓",
        v if v == VK_UP.0 => "↑",
        v if v == VK_HOME.0 => "↖",
        v if v == VK_END.0 => "↘",
        v if v == VK_PRIOR.0 => "⇞",
        v if v == VK_NEXT.0 => "⇟",
        v if (VK_F1.0..=VK_F24.0).contains(&v) => return Some(format!("F{}", v - VK_F1.0 + 1)),
        _ => return None,
    };
    Some(s.to_string())
}

/// The label of a key press from what it typed (`typed`) and its unmodified character
/// (`base`), given the modifiers held.
pub fn label(
    vk: u16,
    extended: bool,
    modifiers: u32,
    typed: Option<String>,
    base: Option<String>,
) -> String {
    if let Some(s) = special(vk, extended) {
        return s;
    }
    let combo = modifiers & (MOD_CONTROL | MOD_OPTION) != 0;
    let text = if combo {
        base.or(typed)
    } else {
        typed.or(base)
    };
    match text {
        Some(t) => t.to_uppercase(),
        None => format!("Key {vk}"),
    }
}

/// The keyboard layout of the app in front (each app can have its own).
pub fn foreground_layout() -> HKL {
    // SAFETY: plain queries; a missing window gives the system default layout.
    unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetKeyboardLayout(thread)
    }
}

/// What a key types in `layout` with the given state, without touching the keyboard's own
/// state (dead keys keep working in the app being typed into).
fn chars(vk: u16, scan: u32, state: &[u8; 256], layout: HKL) -> Option<String> {
    let mut buf = [0u16; 8];
    // SAFETY: plain buffers. Flag 4: don't change the keyboard state (Windows 10 1607+).
    let n = unsafe { ToUnicodeEx(u32::from(vk), scan, state, &mut buf, 4, Some(layout)) };
    // A dead key reports −1 and its character.
    let n = if n < 0 { 1 } else { n as usize };
    let s = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    (!s.is_empty() && s.chars().all(|c| !c.is_control())).then_some(s)
}

/// `(typed, base)` for a key press: what it typed with Shift, Caps Lock and AltGr as held,
/// and its plain character.
pub fn typed_and_base(
    vk: u16,
    scan: u32,
    modifiers: u32,
    caps_lock: bool,
    altgr: bool,
    layout: HKL,
) -> (Option<String>, Option<String>) {
    let mut state = [0u8; 256];
    if modifiers & MOD_SHIFT != 0 {
        state[usize::from(VK_SHIFT.0)] = 0x80;
    }
    if caps_lock {
        state[usize::from(VK_CAPITAL.0)] = 0x01;
    }
    if altgr {
        state[usize::from(VK_CONTROL.0)] = 0x80;
        state[usize::from(VK_MENU.0)] = 0x80;
    }
    let typed = chars(vk, scan, &state, layout);
    let base = chars(vk, scan, &[0u8; 256], layout).or_else(|| {
        // SAFETY: a plain query.
        let c = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_CHAR, Some(layout)) } & 0xFFFF;
        char::from_u32(c)
            .filter(|c| !c.is_control())
            .map(String::from)
    });
    (typed, base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_like_the_mac() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(label(u16::from(b'H'), false, 0, s("h"), s("h")), "H");
        assert_eq!(
            label(u16::from(b'1'), false, MOD_SHIFT, s("!"), s("1")),
            "!"
        );
        // Combos show the base key.
        assert_eq!(
            label(
                u16::from(b'1'),
                false,
                MOD_CONTROL | MOD_SHIFT,
                s("!"),
                s("1")
            ),
            "1"
        );
        assert_eq!(label(VK_RETURN.0, false, 0, None, None), "⏎");
        assert_eq!(label(VK_RETURN.0, true, 0, None, None), "⌤");
        assert_eq!(label(VK_SPACE.0, false, MOD_SHIFT, s(" "), s(" ")), "Space");
        assert_eq!(label(VK_F1.0 + 11, false, 0, None, None), "F12");
    }

    #[test]
    fn reads_the_layout() {
        let layout = foreground_layout();
        let (typed, base) = typed_and_base(u16::from(b'A'), 0x1E, MOD_SHIFT, false, false, layout);
        // Every layout types a letter on that key.
        assert!(typed.is_some() && base.is_some());
    }
}
