//! What keys type, in the user's own keyboard layouts: the layouts set up in GNOME, compiled
//! by libxkbcommon (as the desktop does), with Shift, AltGr, Caps Lock and the chosen layout
//! followed as keys are pressed. Loaded at run time, like winit does, so no build dependency.

use std::ffi::{CStr, CString, c_char};
use std::process::Command;

use xkbcommon_dl::{
    XkbCommon, xkb_context, xkb_context_flags, xkb_key_direction, xkb_keymap,
    xkb_keymap_compile_flags, xkb_rule_names, xkb_state, xkbcommon_option,
};

/// evdev key codes are X key codes less 8.
const EVDEV_OFFSET: u32 = 8;
/// `ISO_Level3_Shift`: a key (usually right Alt) that works as AltGr.
const LEVEL3_SHIFT: u32 = 0xfe03;

/// One layout, as xkb names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub layout: String,
    pub variant: String,
}

impl Layout {
    /// From GNOME's notation: `de`, `de+nodeadkeys`.
    pub fn parse(s: &str) -> Self {
        let (layout, variant) = s.split_once('+').unwrap_or((s, ""));
        Self {
            layout: layout.to_string(),
            variant: variant.to_string(),
        }
    }
}

/// The desktop's keyboard setup: its layouts, which one is in use, and xkb options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Setup {
    pub layouts: Vec<Layout>,
    pub current: usize,
    pub options: String,
}

fn gsettings(key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", key])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The quoted strings in a GVariant text, in order.
fn quoted(text: &str) -> Vec<String> {
    text.split('\'').skip(1).step_by(2).map(String::from).collect()
}

/// Input sources from GVariant text like `[('xkb', 'us'), ('ibus', 'mozc-jp')]`.
fn sources(text: &str) -> Vec<(String, String)> {
    let q = quoted(text);
    q.as_chunks::<2>()
        .0
        .iter()
        .map(|[kind, name]| (kind.clone(), name.clone()))
        .collect()
}

impl Setup {
    /// GNOME's input sources (only keyboard layouts; input methods like IBus are left out),
    /// the one in use first in its most-recently-used list. `None` off GNOME.
    pub fn from_desktop() -> Option<Self> {
        let all = sources(&gsettings("sources")?);
        let xkb: Vec<&String> = all.iter().filter(|(k, _)| k == "xkb").map(|(_, v)| v).collect();
        if xkb.is_empty() {
            return None;
        }
        let in_use = gsettings("mru-sources")
            .map(|t| sources(&t))
            .and_then(|m| m.into_iter().find(|(k, _)| k == "xkb"))
            .map(|(_, v)| v);
        let current = in_use
            .and_then(|v| xkb.iter().position(|x| **x == v))
            .unwrap_or(0);
        Some(Self {
            layouts: xkb.iter().map(|s| Layout::parse(s)).collect(),
            current,
            options: gsettings("xkb-options")
                .map(|t| quoted(&t).join(","))
                .unwrap_or_default(),
        })
    }
}

/// A compiled keymap and the keyboard's state.
pub struct Keyboard {
    xkb: &'static XkbCommon,
    context: *mut xkb_context,
    keymap: *mut xkb_keymap,
    state: *mut xkb_state,
    setup: Setup,
}

// The xkb objects are used by one thread at a time (behind a mutex).
unsafe impl Send for Keyboard {}

impl Keyboard {
    /// Compiles `setup`; `None` if libxkbcommon or the layouts aren't there.
    pub fn new(setup: Setup) -> Option<Self> {
        let xkb = xkbcommon_option()?;
        let join = |f: fn(&Layout) -> &str| {
            CString::new(setup.layouts.iter().map(f).collect::<Vec<_>>().join(",")).ok()
        };
        let layout = join(|l| &l.layout)?;
        let variant = join(|l| &l.variant)?;
        let options = CString::new(setup.options.clone()).ok()?;
        let names = xkb_rule_names {
            rules: std::ptr::null(),
            model: std::ptr::null(),
            layout: layout.as_ptr(),
            variant: variant.as_ptr(),
            options: if setup.options.is_empty() {
                std::ptr::null()
            } else {
                options.as_ptr()
            },
        };
        // SAFETY: plain libxkbcommon calls; every object made here is released in `drop`.
        unsafe {
            let context = (xkb.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if context.is_null() {
                return None;
            }
            let keymap = (xkb.xkb_keymap_new_from_names)(
                context,
                &names,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            if keymap.is_null() {
                (xkb.xkb_context_unref)(context);
                return None;
            }
            let state = (xkb.xkb_state_new)(keymap);
            if state.is_null() {
                (xkb.xkb_keymap_unref)(keymap);
                (xkb.xkb_context_unref)(context);
                return None;
            }
            let mut keyboard = Self {
                xkb,
                context,
                keymap,
                state,
                setup: Setup::default(),
            };
            keyboard.select(setup.current);
            keyboard.setup = setup;
            Some(keyboard)
        }
    }

    /// The desktop's setup, or xkb's default (US) off GNOME.
    pub fn from_desktop() -> Option<Self> {
        Self::new(Setup::from_desktop().unwrap_or_else(|| Setup {
            layouts: vec![Layout::parse("us")],
            ..Setup::default()
        }))
    }

    pub fn setup(&self) -> &Setup {
        &self.setup
    }

    /// Uses layout `index` (the user switched layouts).
    pub fn select(&mut self, index: usize) {
        let index = u32::try_from(index).unwrap_or(0);
        // SAFETY: the state is valid while `self` lives.
        unsafe {
            (self.xkb.xkb_state_update_mask)(self.state, 0, 0, 0, 0, 0, index);
        }
        self.setup.current = index as usize;
    }

    /// A key went down or up (not auto-repeat).
    pub fn update(&mut self, code: u16, pressed: bool) {
        let direction = if pressed {
            xkb_key_direction::XKB_KEY_DOWN
        } else {
            xkb_key_direction::XKB_KEY_UP
        };
        // SAFETY: as above.
        unsafe {
            (self.xkb.xkb_state_update_key)(self.state, u32::from(code) + EVDEV_OFFSET, direction);
        }
    }

    /// What the key types now (with Shift, AltGr and Caps Lock as they are): call before
    /// [`Keyboard::update`] for its press. A dead key gives its accent.
    pub fn typed(&self, code: u16) -> Option<String> {
        let key = u32::from(code) + EVDEV_OFFSET;
        let mut buf = [0 as c_char; 64];
        // SAFETY: the buffer's length is passed; the result is NUL-terminated.
        let text = unsafe {
            (self.xkb.xkb_state_key_get_utf8)(self.state, key, buf.as_mut_ptr(), buf.len());
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        };
        if !text.is_empty() && !text.chars().any(char::is_control) {
            return Some(text);
        }
        // SAFETY: as above.
        let sym = unsafe { (self.xkb.xkb_state_key_get_one_sym)(self.state, key) };
        dead_key(sym).map(String::from)
    }

    /// The key's character with no modifiers, in the layout in use (for shortcuts like
    /// Ctrl+C).
    pub fn base(&self, code: u16) -> Option<String> {
        self.level_sym(code, 0).and_then(|sym| {
            // SAFETY: a plain conversion.
            let c = unsafe { (self.xkb.xkb_keysym_to_utf32)(sym) };
            char::from_u32(c)
                .filter(|c| *c != '\0' && !c.is_control())
                .map(String::from)
                .or_else(|| dead_key(sym).map(String::from))
        })
    }

    /// Whether the key is AltGr (selects a layout's third level) rather than Alt.
    pub fn is_altgr(&self, code: u16) -> bool {
        self.level_sym(code, 0) == Some(LEVEL3_SHIFT)
    }

    fn level_sym(&self, code: u16, level: u32) -> Option<u32> {
        let key = u32::from(code) + EVDEV_OFFSET;
        let layout = u32::try_from(self.setup.current).unwrap_or(0);
        let mut syms: *const u32 = std::ptr::null();
        // SAFETY: libxkbcommon points `syms` at its own array of `n` keysyms.
        unsafe {
            let n = (self.xkb.xkb_keymap_key_get_syms_by_level)(
                self.keymap,
                key,
                layout,
                level,
                &mut syms,
            );
            (n > 0 && !syms.is_null()).then(|| *syms)
        }
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        // SAFETY: made in `new`, released once.
        unsafe {
            (self.xkb.xkb_state_unref)(self.state);
            (self.xkb.xkb_keymap_unref)(self.keymap);
            (self.xkb.xkb_context_unref)(self.context);
        }
    }
}

/// The accent a dead key adds, shown on its own.
fn dead_key(sym: u32) -> Option<&'static str> {
    Some(match sym {
        0xfe50 => "`",
        0xfe51 => "´",
        0xfe52 => "^",
        0xfe53 => "~",
        0xfe54 => "¯",
        0xfe55 => "˘",
        0xfe56 => "˙",
        0xfe57 => "¨",
        0xfe58 => "˚",
        0xfe59 => "˝",
        0xfe5a => "ˇ",
        0xfe5b => "¸",
        0xfe5c => "˛",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(layouts: &str) -> Option<Keyboard> {
        Keyboard::new(Setup {
            layouts: layouts.split(',').map(Layout::parse).collect(),
            current: 0,
            options: String::new(),
        })
    }

    /// Presses and releases `code` with `held` keys down, returning what it typed.
    fn type_key(k: &mut Keyboard, held: &[u16], code: u16) -> Option<String> {
        for &h in held {
            k.update(h, true);
        }
        let typed = k.typed(code);
        k.update(code, true);
        k.update(code, false);
        for &h in held {
            k.update(h, false);
        }
        typed
    }

    const SHIFT: u16 = 42;
    const RIGHT_ALT: u16 = 100;
    const KEY_Q: u16 = 16;
    const KEY_Y: u16 = 21;
    const KEY_Z: u16 = 44;
    const KEY_C: u16 = 46;
    const KEY_2: u16 = 3;
    const KEY_EQUAL: u16 = 13;

    #[test]
    fn parses_gnome_sources() {
        assert_eq!(
            sources("[('xkb', 'us'), ('ibus', 'mozc-jp'), ('xkb', 'de+nodeadkeys')]"),
            vec![
                ("xkb".into(), "us".into()),
                ("ibus".into(), "mozc-jp".into()),
                ("xkb".into(), "de+nodeadkeys".into())
            ]
        );
        assert_eq!(
            Layout::parse("de+nodeadkeys"),
            Layout {
                layout: "de".into(),
                variant: "nodeadkeys".into()
            }
        );
        assert!(sources("@a(ss) []").is_empty());
    }

    #[test]
    fn follows_the_layout() {
        // Skipped where libxkbcommon isn't installed.
        if xkbcommon_option().is_none() {
            return;
        }
        let mut de = keyboard("de").unwrap();
        assert_eq!(type_key(&mut de, &[], KEY_Z).as_deref(), Some("y"));
        assert_eq!(type_key(&mut de, &[], KEY_Y).as_deref(), Some("z"));
        assert_eq!(type_key(&mut de, &[SHIFT], KEY_2).as_deref(), Some("\""));
        // AltGr+Q is @ on a German keyboard, and right Alt is AltGr there.
        assert!(de.is_altgr(RIGHT_ALT));
        assert_eq!(type_key(&mut de, &[RIGHT_ALT], KEY_Q).as_deref(), Some("@"));
        // The accent key is a dead key.
        assert_eq!(type_key(&mut de, &[], KEY_EQUAL).as_deref(), Some("´"));

        let mut ru = keyboard("ru").unwrap();
        assert_eq!(type_key(&mut ru, &[], KEY_C).as_deref(), Some("с"));
        assert_eq!(ru.base(KEY_C).as_deref(), Some("с"));

        let mut fr = keyboard("fr").unwrap();
        assert_eq!(type_key(&mut fr, &[], KEY_Q).as_deref(), Some("a"));

        let us = keyboard("us").unwrap();
        assert!(!us.is_altgr(RIGHT_ALT));
    }

    #[test]
    fn switches_layouts() {
        if xkbcommon_option().is_none() {
            return;
        }
        let mut k = keyboard("us,de").unwrap();
        assert_eq!(type_key(&mut k, &[], KEY_Z).as_deref(), Some("z"));
        k.select(1);
        assert_eq!(type_key(&mut k, &[], KEY_Z).as_deref(), Some("y"));
        assert_eq!(k.base(KEY_Z).as_deref(), Some("y"));
    }
}
